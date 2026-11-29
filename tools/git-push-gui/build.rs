use std::fs;
use std::path::Path;

/// Generates a clean multi-resolution 16/32/48/256px Git-themed Fluent icon (.ico)
/// and embeds it into the PE resources of GitPushGUI.exe.
fn main() {
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let ico_path = Path::new(&out_dir).join("git_push_gui.ico");
    write_multi_res_ico(&ico_path);

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().unwrap());
    res.set("ProductName", "GitPushGUI");
    res.set("FileDescription", "Universal Fluent Git Push GUI");
    let _ = res.compile();
}

fn write_multi_res_ico(path: &Path) {
    let sizes: [u32; 4] = [16, 32, 48, 256];
    let mut images: Vec<(u32, Vec<u8>)> = Vec::new();
    for &sz in &sizes {
        images.push((sz, make_bmp_dib(sz)));
    }
    let mut buf = Vec::new();
    // ICONDIR header
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&(images.len() as u16).to_le_bytes());

    let mut offset = 6u32 + (images.len() as u32) * 16;
    for (sz, data) in &images {
        let b = if *sz >= 256 { 0u8 } else { *sz as u8 };
        buf.push(b);
        buf.push(b);
        buf.push(0);
        buf.push(0);
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&32u16.to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in images {
        buf.extend_from_slice(&data);
    }
    let _ = fs::write(path, buf);
}

fn make_bmp_dib(sz: u32) -> Vec<u8> {
    let mut dib = Vec::new();
    let w = sz as i32;
    let h = (sz * 2) as i32;
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&w.to_le_bytes());
    dib.extend_from_slice(&h.to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    let fsz = sz as f32;
    let r = fsz * 0.22;
    for y_inv in 0..sz {
        let y = (sz - 1 - y_inv) as f32 + 0.5;
        for x_i in 0..sz {
            let x = x_i as f32 + 0.5;
            let inside = in_round_rect(x, y, 0.0, 0.0, fsz, fsz, r);
            if !inside {
                dib.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // Fluent blue-teal gradient with crisp white upward push arrow
            let t = y / fsz;
            let (mut b, mut g, mut red) = (
                (212.0 - 35.0 * t) as u8,
                (120.0 - 20.0 * t) as u8,
                (16.0 + 18.0 * t) as u8,
            );
            let nx = (x - fsz * 0.5) / fsz;
            let ny = (y - fsz * 0.5) / fsz;
            let in_stem = nx.abs() <= 0.09 && ny >= -0.10 && ny <= 0.28;
            let in_head = ny >= -0.30 && ny <= 0.02 && nx.abs() <= (ny + 0.30) * 0.95;
            if in_stem || in_head {
                b = 255;
                g = 255;
                red = 255;
            }
            dib.extend_from_slice(&[b, g, red, 255]);
        }
    }
    let mask_row = ((sz + 31) / 32) * 4;
    dib.resize(dib.len() + (mask_row * sz) as usize, 0);
    dib
}

fn in_round_rect(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> bool {
    let cx = x.clamp(l + rad, r - rad);
    let cy = y.clamp(t + rad, b - rad);
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= rad * rad
}
