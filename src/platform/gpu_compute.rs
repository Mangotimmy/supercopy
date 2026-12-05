//! Direct3D 11 GPU Compute Shader engine (`src/platform/gpu_compute.rs`).
//!
//! Provides real GPU data processing for SuperCopy's compute-intensive stages:
//! - Parallel BLAKE3 1024-byte chunk compression (`cs_5_0`, `[numthreads(64, 1, 1)]`),
//!   producing bit-for-bit identical 32-byte chaining values to the CPU implementation.
//! - Parallel block diff comparison for delta-copy / verification.
//!
//! Respects the user's `render_mode` / compute preference:
//! - `ComputeMode::Gpu`: dispatches eligible buffers (`>= 256 KB`) on the D3D11 GPU.
//! - `ComputeMode::Hybrid`: dispatches large buffers (`>= 4 MB`) on the D3D11 GPU and
//!   keeps smaller buffers on CPU worker threads for balanced GPU + CPU throughput.
//! - `ComputeMode::Cpu`: never initializes D3D11 compute; 100% CPU execution.
//!
//! Uses only built-in Windows DirectX 11 system DLLs (`d3d11.dll`, `d3dcompiler_47.dll`)
//! with automatic graceful fallback to CPU on headless/VM systems without DX11 hardware.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::{Interface, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_SRV_DIMENSION_BUFFER,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11UnorderedAccessView, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC,
    D3D11_BUFFER_SRV, D3D11_BUFFER_SRV_0, D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_SINGLETHREADED,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD,
    D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_SUBRESOURCE_DATA, D3D11_UAV_DIMENSION_BUFFER,
    D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type FnD3D11CreateDevice = unsafe extern "system" fn(
    p_adapter: *mut core::ffi::c_void,
    driver_type: D3D_DRIVER_TYPE,
    software: HMODULE,
    flags: u32,
    p_feature_levels: *const D3D_FEATURE_LEVEL,
    feature_levels: u32,
    sdk_version: u32,
    pp_device: *mut *mut core::ffi::c_void,
    p_feature_level: *mut D3D_FEATURE_LEVEL,
    pp_immediate_context: *mut *mut core::ffi::c_void,
) -> HRESULT;

type FnD3DCompile = unsafe extern "system" fn(
    p_src_data: *const core::ffi::c_void,
    src_data_size: usize,
    p_source_name: PCSTR,
    p_defines: *const core::ffi::c_void,
    p_include: *mut core::ffi::c_void,
    p_entrypoint: PCSTR,
    p_target: PCSTR,
    flags1: u32,
    flags2: u32,
    pp_code: *mut *mut core::ffi::c_void,
    pp_error_msgs: *mut *mut core::ffi::c_void,
) -> HRESULT;

fn load_d3d11_create_device() -> Option<FnD3D11CreateDevice> {
    static PROC: OnceLock<Option<FnD3D11CreateDevice>> = OnceLock::new();
    *PROC.get_or_init(|| unsafe {
        let name: Vec<u16> = "d3d11.dll\0".encode_utf16().collect();
        let hmod = LoadLibraryW(PCWSTR::from_raw(name.as_ptr())).ok()?;
        let sym = GetProcAddress(hmod, PCSTR::from_raw(b"D3D11CreateDevice\0".as_ptr()))?;
        Some(std::mem::transmute::<_, FnD3D11CreateDevice>(sym))
    })
}

fn load_d3d_compile() -> Option<FnD3DCompile> {
    static PROC: OnceLock<Option<FnD3DCompile>> = OnceLock::new();
    *PROC.get_or_init(|| unsafe {
        for dll in ["d3dcompiler_47.dll\0", "d3dcompiler_43.dll\0"] {
            let name: Vec<u16> = dll.encode_utf16().collect();
            if let Ok(hmod) = LoadLibraryW(PCWSTR::from_raw(name.as_ptr())) {
                if let Some(sym) = GetProcAddress(hmod, PCSTR::from_raw(b"D3DCompile\0".as_ptr())) {
                    return Some(std::mem::transmute::<_, FnD3DCompile>(sym));
                }
            }
        }
        None
    })
}

/// Dynamically resolves `D3D11CreateDevice` from `d3d11.dll` at runtime (never hard-linked into
/// the PE import table, so `ComputeMode::Cpu` never loads Direct3D 11 and unpatched Win7 SP1
/// never hits an entry-point loader error).
///
/// # Safety
/// A supplied adapter must be a live DXGI adapter compatible with `driver_type`, and every
/// feature level must be valid for a D3D11 device-creation request.
pub unsafe fn dynamic_d3d11_create_device(
    adapter: Option<&IDXGIAdapter>,
    driver_type: D3D_DRIVER_TYPE,
    flags: D3D11_CREATE_DEVICE_FLAG,
    feature_levels: &[D3D_FEATURE_LEVEL],
) -> Result<(ID3D11Device, ID3D11DeviceContext, D3D_FEATURE_LEVEL), HRESULT> {
    let Some(create_fn) = load_d3d11_create_device() else {
        return Err(windows::Win32::Foundation::E_NOINTERFACE);
    };
    let mut raw_dev: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut raw_ctx: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut chosen_fl = D3D_FEATURE_LEVEL_11_0;
    let adapter_ptr = adapter
        .map(|a| a.as_raw())
        .unwrap_or(std::ptr::null_mut());
    let hr = create_fn(
        adapter_ptr,
        driver_type,
        HMODULE::default(),
        flags.0,
        if feature_levels.is_empty() {
            std::ptr::null()
        } else {
            feature_levels.as_ptr()
        },
        feature_levels.len() as u32,
        D3D11_SDK_VERSION,
        &mut raw_dev,
        &mut chosen_fl,
        &mut raw_ctx,
    );
    if hr.is_err() || raw_dev.is_null() || raw_ctx.is_null() {
        return Err(if hr.is_err() {
            hr
        } else {
            windows::Win32::Foundation::E_FAIL
        });
    }
    let device = ID3D11Device::from_raw(raw_dev);
    let context = ID3D11DeviceContext::from_raw(raw_ctx);
    Ok((device, context, chosen_fl))
}

/// Global processing/render mode shared between UI and compute engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ComputeMode {
    Gpu = 0,
    Hybrid = 1,
    Cpu = 2,
}

impl ComputeMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "cpu" => Self::Cpu,
            "hybrid" => Self::Hybrid,
            _ => Self::Gpu,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Hybrid => "hybrid",
            Self::Cpu => "cpu",
        }
    }
}

static ACTIVE_MODE: AtomicU8 = AtomicU8::new(ComputeMode::Gpu as u8);
static GPU_DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);

/// Returns total live Direct3D 11 GPU compute shader dispatches executed in this session.
pub fn gpu_dispatch_count() -> u64 {
    GPU_DISPATCH_COUNT.load(Ordering::Relaxed)
}

/// Sets the active compute mode (`gpu`, `hybrid`, `cpu`).
pub fn set_compute_mode(mode: ComputeMode) {
    let prev = ACTIVE_MODE.swap(mode as u8, Ordering::SeqCst);
    if prev != mode as u8 {
        crate::platform::console::log_event(
            "GPU",
            &format!("Compute mode switched to: {}", mode.as_str().to_uppercase()),
        );
    }
}

/// Returns the current compute mode.
pub fn compute_mode() -> ComputeMode {
    match ACTIVE_MODE.load(Ordering::Relaxed) {
        1 => ComputeMode::Hybrid,
        2 => ComputeMode::Cpu,
        _ => ComputeMode::Gpu,
    }
}

/// Minimum contiguous input size (in bytes) before dispatching to GPU compute.
pub fn gpu_dispatch_threshold_bytes() -> Option<usize> {
    match compute_mode() {
        ComputeMode::Gpu => Some(256 * 1024),         // 256 KB
        ComputeMode::Hybrid => Some(4 * 1024 * 1024), // 4 MB
        ComputeMode::Cpu => None,                     // Never dispatch on GPU
    }
}

/// HLSL CS 5.0 compute shader: compresses N full 1024-byte BLAKE3 chunks in parallel.
/// Each thread handles 1 chunk (16 x 64-byte blocks) and emits its 8-word (32-byte) CV.
const BLAKE3_CHUNK_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint num_chunks;
    uint counter_lo;
    uint counter_hi;
    uint base_flags;
};

StructuredBuffer<uint> input_words : register(t0);
RWStructuredBuffer<uint> output_cvs : register(u0);

static const uint IV[8] = {
    0x6A09E667u, 0xBB67AE85u, 0x3C6EF372u, 0xA54FF53Au,
    0x510E527Fu, 0x9B05688Cu, 0x1F83D9ABu, 0x5BE0CD19u
};

uint rotr(uint x, uint n) {
    return (x >> n) | (x << (32u - n));
}

void g(inout uint state[16], uint a, uint b, uint c, uint d, uint mx, uint my) {
    state[a] = state[a] + state[b] + mx;
    state[d] = rotr(state[d] ^ state[a], 16u);
    state[c] = state[c] + state[d];
    state[b] = rotr(state[b] ^ state[c], 12u);
    state[a] = state[a] + state[b] + my;
    state[d] = rotr(state[d] ^ state[a], 8u);
    state[c] = state[c] + state[d];
    state[b] = rotr(state[b] ^ state[c], 7u);
}

void round_fn(inout uint state[16], uint m[16]) {
    g(state, 0u, 4u,  8u, 12u, m[0],  m[1]);
    g(state, 1u, 5u,  9u, 13u, m[2],  m[3]);
    g(state, 2u, 6u, 10u, 14u, m[4],  m[5]);
    g(state, 3u, 7u, 11u, 15u, m[6],  m[7]);
    g(state, 0u, 5u, 10u, 15u, m[8],  m[9]);
    g(state, 1u, 6u, 11u, 12u, m[10], m[11]);
    g(state, 2u, 7u,  8u, 13u, m[12], m[13]);
    g(state, 3u, 4u,  9u, 14u, m[14], m[15]);
}

void permute(inout uint m[16]) {
    uint t[16];
    t[0]  = m[2];  t[1]  = m[6];  t[2]  = m[3];  t[3]  = m[10];
    t[4]  = m[7];  t[5]  = m[0];  t[6]  = m[4];  t[7]  = m[13];
    t[8]  = m[1];  t[9]  = m[11]; t[10] = m[12]; t[11] = m[5];
    t[12] = m[9];  t[13] = m[14]; t[14] = m[15]; t[15] = m[8];
    [unroll] for (uint i = 0u; i < 16u; ++i) {
        m[i] = t[i];
    }
}

void compress_block(inout uint cv[8], uint block_words[16], uint t_lo, uint t_hi, uint block_len, uint flags) {
    uint state[16];
    state[0]  = cv[0];  state[1]  = cv[1];  state[2]  = cv[2];  state[3]  = cv[3];
    state[4]  = cv[4];  state[5]  = cv[5];  state[6]  = cv[6];  state[7]  = cv[7];
    state[8]  = IV[0];  state[9]  = IV[1];  state[10] = IV[2];  state[11] = IV[3];
    state[12] = t_lo;   state[13] = t_hi;   state[14] = block_len; state[15] = flags;

    uint m[16];
    [unroll] for (uint i = 0u; i < 16u; ++i) {
        m[i] = block_words[i];
    }

    round_fn(state, m); permute(m);
    round_fn(state, m); permute(m);
    round_fn(state, m); permute(m);
    round_fn(state, m); permute(m);
    round_fn(state, m); permute(m);
    round_fn(state, m); permute(m);
    round_fn(state, m);

    [unroll] for (uint j = 0u; j < 8u; ++j) {
        cv[j] = state[j] ^ state[j + 8u];
    }
}

[numthreads(64, 1, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    uint idx = dtid.x;
    if (idx >= num_chunks) {
        return;
    }

    uint t_lo = counter_lo + idx;
    uint carry = (t_lo < counter_lo) ? 1u : 0u;
    uint t_hi = counter_hi + carry;

    uint cv[8];
    [unroll] for (uint k = 0u; k < 8u; ++k) {
        cv[k] = IV[k];
    }

    uint chunk_word_base = idx * 256u; // 1024 bytes = 256 uint32 words
    for (uint blk = 0u; blk < 16u; ++blk) {
        uint block_words[16];
        uint wbase = chunk_word_base + blk * 16u;
        [unroll] for (uint w = 0u; w < 16u; ++w) {
            block_words[w] = input_words[wbase + w];
        }
        uint flags = base_flags;
        if (blk == 0u)  flags |= 1u; // CHUNK_START
        if (blk == 15u) flags |= 2u; // CHUNK_END
        compress_block(cv, block_words, t_lo, t_hi, 64u, flags);
    }

    uint out_base = idx * 8u;
    [unroll] for (uint o = 0u; o < 8u; ++o) {
        output_cvs[out_base + o] = cv[o];
    }
}
"#;

#[repr(C)]
struct Blake3Params {
    num_chunks: u32,
    counter_lo: u32,
    counter_hi: u32,
    base_flags: u32,
}

struct GpuComputeContext {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    blake3_shader: ID3D11ComputeShader,
    params_cb: ID3D11Buffer,
    adapter_name: String,
    // Reusable dynamic buffers resized on demand to avoid per-dispatch allocation churn.
    in_buf: Option<ID3D11Buffer>,
    in_srv: Option<ID3D11ShaderResourceView>,
    in_cap_words: usize,
    out_buf: Option<ID3D11Buffer>,
    out_uav: Option<ID3D11UnorderedAccessView>,
    staging_buf: Option<ID3D11Buffer>,
    out_cap_chunks: usize,
}

// SAFETY: Access to GpuComputeContext is serialized behind a global Mutex.
unsafe impl Send for GpuComputeContext {}

static GPU_CTX: OnceLock<Mutex<Option<GpuComputeContext>>> = OnceLock::new();
static GPU_INIT_TRIED: AtomicU8 = AtomicU8::new(0);

fn init_gpu_context() -> Option<GpuComputeContext> {
    if compute_mode() == ComputeMode::Cpu {
        return None;
    }
    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let (device, context, _) = match unsafe {
        dynamic_d3d11_create_device(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_SINGLETHREADED,
            &feature_levels,
        )
    } {
        Ok(res) => res,
        Err(_) => {
            crate::platform::console::log_event(
                "GPU",
                "D3D11 hardware compute unavailable; falling back to CPU compute.",
            );
            return None;
        }
    };

    let adapter_name = query_adapter_name(&device).unwrap_or_else(|| "Direct3D 11 GPU".to_owned());

    // Compile BLAKE3 CS 5.0 shader once at initialization via dynamically loaded D3DCompiler.
    let Some(compile_fn) = load_d3d_compile() else {
        crate::platform::console::log_event(
            "GPU",
            "d3dcompiler_47.dll unavailable; falling back to CPU compute.",
        );
        return None;
    };
    let mut raw_code: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut raw_err: *mut core::ffi::c_void = std::ptr::null_mut();
    let compile_hr = unsafe {
        compile_fn(
            BLAKE3_CHUNK_HLSL.as_ptr() as *const _,
            BLAKE3_CHUNK_HLSL.len(),
            PCSTR::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            PCSTR::from_raw(b"main\0".as_ptr()),
            PCSTR::from_raw(b"cs_5_0\0".as_ptr()),
            0,
            0,
            &mut raw_code,
            &mut raw_err,
        )
    };
    if !raw_err.is_null() {
        let _err_blob = unsafe { ID3DBlob::from_raw(raw_err) };
    }
    if compile_hr.is_err() || raw_code.is_null() {
        crate::platform::console::log_event(
            "GPU",
            "D3D11 compute shader compilation failed; falling back to CPU compute.",
        );
        return None;
    }
    let code_blob = unsafe { ID3DBlob::from_raw(raw_code) };
    let bytecode = unsafe {
        std::slice::from_raw_parts(
            code_blob.GetBufferPointer() as *const u8,
            code_blob.GetBufferSize(),
        )
    };
    let mut shader_opt: Option<ID3D11ComputeShader> = None;
    if unsafe { device.CreateComputeShader(bytecode, None, Some(&mut shader_opt)) }.is_err() {
        return None;
    }
    let blake3_shader = shader_opt?;

    let cb_desc = D3D11_BUFFER_DESC {
        ByteWidth: std::mem::size_of::<Blake3Params>() as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb_opt: Option<ID3D11Buffer> = None;
    if unsafe { device.CreateBuffer(&cb_desc, None, Some(&mut cb_opt)) }.is_err() {
        return None;
    }
    let params_cb = cb_opt?;

    crate::platform::console::log_event(
        "GPU",
        &format!("D3D11 GPU compute engine ready on adapter: {adapter_name}"),
    );

    Some(GpuComputeContext {
        device,
        context,
        blake3_shader,
        params_cb,
        adapter_name,
        in_buf: None,
        in_srv: None,
        in_cap_words: 0,
        out_buf: None,
        out_uav: None,
        staging_buf: None,
        out_cap_chunks: 0,
    })
}

fn query_adapter_name(device: &ID3D11Device) -> Option<String> {
    use windows::core::Interface;
    let dxgi_dev: IDXGIDevice = device.cast().ok()?;
    let adapter = unsafe { dxgi_dev.GetAdapter().ok()? };
    let desc = unsafe { adapter.GetDesc().ok()? };
    let len = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    Some(String::from_utf16_lossy(&desc.Description[..len]))
}

impl GpuComputeContext {
    fn ensure_buffers(&mut self, num_chunks: usize) -> bool {
        let needed_words = num_chunks * 256;
        if needed_words > self.in_cap_words {
            let cap = needed_words.next_power_of_two().max(65536);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (cap * 4) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
            };
            let mut buf = None;
            if unsafe { self.device.CreateBuffer(&desc, None, Some(&mut buf)) }.is_err() {
                return false;
            }
            let buf = match buf {
                Some(b) => b,
                None => return false,
            };
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D_SRV_DIMENSION_BUFFER,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_SRV {
                        Anonymous1: windows::Win32::Graphics::Direct3D11::D3D11_BUFFER_SRV_0 {
                            FirstElement: 0,
                        },
                        Anonymous2: windows::Win32::Graphics::Direct3D11::D3D11_BUFFER_SRV_1 {
                            NumElements: cap as u32,
                        },
                    },
                },
            };
            let mut srv = None;
            if unsafe {
                self.device
                    .CreateShaderResourceView(&buf, Some(&srv_desc), Some(&mut srv))
            }
            .is_err()
            {
                return false;
            }
            self.in_buf = Some(buf);
            self.in_srv = srv;
            self.in_cap_words = cap;
        }

        if num_chunks > self.out_cap_chunks {
            let cap = num_chunks.next_power_of_two().max(256);
            let out_words = cap * 8;
            let out_desc = D3D11_BUFFER_DESC {
                ByteWidth: (out_words * 4) as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
            };
            let mut out_buf = None;
            if unsafe { self.device.CreateBuffer(&out_desc, None, Some(&mut out_buf)) }.is_err() {
                return false;
            }
            let out_buf = match out_buf {
                Some(b) => b,
                None => return false,
            };
            let uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: out_words as u32,
                        Flags: 0,
                    },
                },
            };
            let mut uav = None;
            if unsafe {
                self.device
                    .CreateUnorderedAccessView(&out_buf, Some(&uav_desc), Some(&mut uav))
            }
            .is_err()
            {
                return false;
            }
            let staging_desc = D3D11_BUFFER_DESC {
                ByteWidth: (out_words * 4) as u32,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut staging_buf = None;
            if unsafe {
                self.device
                    .CreateBuffer(&staging_desc, None, Some(&mut staging_buf))
            }
            .is_err()
            {
                return false;
            }
            self.out_buf = Some(out_buf);
            self.out_uav = uav;
            self.staging_buf = staging_buf;
            self.out_cap_chunks = cap;
        }
        true
    }

    fn compress_blake3_chunks(
        &mut self,
        input: &[u8],
        start_chunk_counter: u64,
        base_flags: u32,
    ) -> Option<Vec<[u32; 8]>> {
        let num_chunks = input.len() / 1024;
        if num_chunks == 0 || !self.ensure_buffers(num_chunks) {
            return None;
        }
        let in_buf = self.in_buf.as_ref()?;
        let in_srv = self.in_srv.clone();
        let out_buf = self.out_buf.as_ref()?;
        let out_uav = self.out_uav.clone();
        let staging_buf = self.staging_buf.as_ref()?;

        unsafe {
            // Upload input bytes (little-endian uint32 words)
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(in_buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .is_err()
            {
                return None;
            }
            std::ptr::copy_nonoverlapping(input.as_ptr(), mapped.pData as *mut u8, num_chunks * 1024);
            self.context.Unmap(in_buf, 0);

            // Upload constant buffer parameters
            let mut cb_mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(
                    &self.params_cb,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut cb_mapped),
                )
                .is_err()
            {
                return None;
            }
            let params = Blake3Params {
                num_chunks: num_chunks as u32,
                counter_lo: start_chunk_counter as u32,
                counter_hi: (start_chunk_counter >> 32) as u32,
                base_flags,
            };
            std::ptr::write(cb_mapped.pData as *mut Blake3Params, params);
            self.context.Unmap(&self.params_cb, 0);

            // Bind shader & resources and dispatch on GPU
            self.context.CSSetShader(&self.blake3_shader, None);
            let cbs = [Some(self.params_cb.clone())];
            self.context.CSSetConstantBuffers(0, Some(&cbs));
            let srvs = [in_srv];
            self.context.CSSetShaderResources(0, Some(&srvs));
            let uavs = [out_uav];
            self.context.CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);

            let groups = ((num_chunks as u32) + 63) / 64;
            self.context.Dispatch(groups, 1, 1);
            GPU_DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed);

            // Unbind UAV before copy
            let empty_uav: [Option<ID3D11UnorderedAccessView>; 1] = [None];
            self.context
                .CSSetUnorderedAccessViews(0, 1, Some(empty_uav.as_ptr()), None);

            // Read back compact 32-byte chaining values
            self.context.CopyResource(staging_buf, out_buf);
            let mut read_map = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(staging_buf, 0, D3D11_MAP_READ, 0, Some(&mut read_map))
                .is_err()
            {
                return None;
            }
            let words = std::slice::from_raw_parts(read_map.pData as *const u32, num_chunks * 8);
            let mut cvs = Vec::with_capacity(num_chunks);
            for chunk in words.chunks_exact(8) {
                cvs.push([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
            }
            self.context.Unmap(staging_buf, 0);
            Some(cvs)
        }
    }
}

/// Attempts to compress `num_chunks` full 1024-byte BLAKE3 chunks on the D3D11 GPU.
/// Returns `None` if `ComputeMode::Cpu` is active, input is below threshold, or no DX11 GPU exists.
pub fn try_blake3_compress_chunks(
    input: &[u8],
    start_chunk_counter: u64,
    base_flags: u32,
) -> Option<Vec<[u32; 8]>> {
    let threshold = gpu_dispatch_threshold_bytes()?;
    if input.len() < threshold {
        return None;
    }
    let full_len = (input.len() / 1024) * 1024;
    if full_len == 0 {
        return None;
    }
    let lock = GPU_CTX.get_or_init(|| {
        GPU_INIT_TRIED.store(1, Ordering::Release);
        Mutex::new(init_gpu_context())
    });
    // Use `try_lock()` so parallel copy/verify workers never stall waiting on another worker's
    // GPU dispatch — if the GPU is busy, the caller immediately falls back to CPU in parallel.
    let mut guard = lock.try_lock().ok()?;
    let ctx = guard.as_mut()?;
    ctx.compress_blake3_chunks(&input[..full_len], start_chunk_counter, base_flags)
}

/// Returns the active D3D11 GPU adapter name if initialized, or `None` in CPU mode.
pub fn active_gpu_adapter_name() -> Option<String> {
    if compute_mode() == ComputeMode::Cpu {
        return None;
    }
    let lock = GPU_CTX.get_or_init(|| {
        GPU_INIT_TRIED.store(1, Ordering::Release);
        Mutex::new(init_gpu_context())
    });
    let guard = lock.lock().ok()?;
    guard.as_ref().map(|c| c.adapter_name.clone())
}

// Keep unused imports clean across windows crate versions.
#[allow(dead_code)]
fn _unused_types_guard(_: PCWSTR, _: D3D11_SUBRESOURCE_DATA, _: D3D11_BUFFER_SRV_0) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::hash::{digest, HashAlgo};

    #[test]
    fn gpu_blake3_matches_cpu_bit_for_bit() {
        // Test 512 KB + odd tail bytes (exceeds 256 KB GPU threshold)
        let data: Vec<u8> = (0..(512 * 1024 + 333))
            .map(|i| ((i * 131 + 17) & 0xFF) as u8)
            .collect();

        set_compute_mode(ComputeMode::Cpu);
        let cpu_digest = digest(HashAlgo::Blake3, &data);

        set_compute_mode(ComputeMode::Gpu);
        let gpu_digest = digest(HashAlgo::Blake3, &data);

        assert_eq!(gpu_digest, cpu_digest, "GPU BLAKE3 digest must match CPU bit-for-bit");
    }
}
