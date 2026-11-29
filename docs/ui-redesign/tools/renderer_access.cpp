#include "renderer_access.h"

#include <windows.h>
#include <d2d1.h>
#include <dwrite.h>

#include <algorithm>
#include <cstdint>
#include <string>
#include <vector>

#include "core/Common.h"
#include "core/JobItem.h"
#include "core/StateMachineHarness.h"

#define private public
#include "ui/Renderer.h"
#undef private

using supercopy::ComPtr;

HRESULT RenderFrameToDib(supercopy::ui::Renderer& renderer, const supercopy::ui::Layout& layout,
                         const supercopy::ui::UiModel& model,
                         const supercopy::ui::IRowSource& rows, UINT dpi, int pixelWidth,
                         int pixelHeight, std::vector<unsigned char>& outBgra) {
    if (pixelWidth <= 0 || pixelHeight <= 0) {
        return E_INVALIDARG;
    }
    if (!renderer.m_factory) {
        if (!renderer.Initialize()) {
            return E_FAIL;
        }
    }

    BITMAPINFO info{};
    info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = pixelWidth;
    info.bmiHeader.biHeight = -pixelHeight;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    void* bits = nullptr;
    HBITMAP dib = CreateDIBSection(nullptr, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
    if (dib == nullptr || bits == nullptr) {
        return E_FAIL;
    }
    HDC memory = CreateCompatibleDC(nullptr);
    HGDIOBJ previous = SelectObject(memory, dib);

    ComPtr<ID2D1DCRenderTarget> target;
    D2D1_RENDER_TARGET_PROPERTIES properties = D2D1::RenderTargetProperties();
    properties.dpiX = static_cast<float>(dpi == 0 ? 96 : dpi);
    properties.dpiY = static_cast<float>(dpi == 0 ? 96 : dpi);
    properties.pixelFormat =
        D2D1::PixelFormat(DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_PREMULTIPLIED);
    HRESULT hr = renderer.m_factory->CreateDCRenderTarget(&properties, target.GetAddressOf());
    if (FAILED(hr)) {
        SelectObject(memory, previous);
        DeleteObject(dib);
        DeleteDC(memory);
        return hr;
    }
    RECT targetRect{ 0, 0, pixelWidth, pixelHeight };
    hr = target->BindDC(memory, &targetRect);
    if (FAILED(hr)) {
        SelectObject(memory, previous);
        DeleteObject(dib);
        DeleteDC(memory);
        return hr;
    }

    renderer.ReleaseDeviceResources();
    renderer.m_renderTarget.Attach(reinterpret_cast<ID2D1HwndRenderTarget*>(target.Detach()));
    hr = renderer.Draw(nullptr, layout, model, rows);
    renderer.ReleaseDeviceResources();

    const size_t stride = static_cast<size_t>(pixelWidth) * 4u;
    outBgra.assign(stride * static_cast<size_t>(pixelHeight), 0);
    const unsigned char* source = static_cast<const unsigned char*>(bits);
    std::copy(source, source + outBgra.size(), outBgra.begin());

    SelectObject(memory, previous);
    DeleteObject(dib);
    DeleteDC(memory);
    return hr;
}
