#include "catch.hpp"
#include "ui/TrayIcon.h"

using namespace supercopy::ui;

TEST_CASE("Tray balloons are always silent", "[Tray]") {
    // DESIGN section 21: no sounds. Every balloon must carry NIIF_NOSOUND.
    const DWORD info = TrayIcon::BalloonInfoFlags(false);
    const DWORD warning = TrayIcon::BalloonInfoFlags(true);
    REQUIRE((info & NIIF_NOSOUND) != 0);
    REQUIRE((warning & NIIF_NOSOUND) != 0);
    REQUIRE((info & NIIF_INFO) != 0);
    REQUIRE((warning & NIIF_WARNING) != 0);
    REQUIRE((info & NIIF_WARNING) == 0);
}
