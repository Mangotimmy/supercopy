#pragma once

#include <windows.h>
#include <d2d1.h>

#include <vector>

namespace supercopy {
namespace ui {
class Renderer;
struct Layout;
struct UiModel;
class IRowSource;
} // namespace ui
} // namespace supercopy

// Test-only helper: renders one MainWindow frame into a 32-bit top-down BGRA buffer with a DC
// render target (no visible desktop required). Implemented in renderer_access.cpp, which
// compiles Renderer.h with relaxed access control.
HRESULT RenderFrameToDib(supercopy::ui::Renderer& renderer, const supercopy::ui::Layout& layout,
                         const supercopy::ui::UiModel& model,
                         const supercopy::ui::IRowSource& rows, UINT dpi, int pixelWidth,
                         int pixelHeight, std::vector<unsigned char>& outBgra);
