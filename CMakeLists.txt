cmake_minimum_required(VERSION 3.15)
project(SuperCopy VERSION 1.0.0 LANGUAGES CXX RC)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

# Common compiler definitions for Win7 SP1+ compatibility and Unicode
add_compile_definitions(
    _WIN32_WINNT=0x0601
    WINVER=0x0601
    UNICODE
    _UNICODE
    NOMINMAX
    WIN32_LEAN_AND_MEAN
)

if(MSVC)
    add_compile_options(
        /W4
        /permissive-
        /EHsc
    )
endif()

# Core static library
file(GLOB_RECURSE CORE_SRCS
    src/core/*.cpp
    src/core/*.h
)

add_library(supercopy_core STATIC ${CORE_SRCS})
target_include_directories(supercopy_core PUBLIC src)
target_link_libraries(supercopy_core PUBLIC
    advapi32
    shlwapi
    bcrypt
    ole32
    uuid
    winhttp
)

# Apply Static CRT (/MT, /MTd)
set_property(TARGET supercopy_core PROPERTY MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

# Test-only build of the core with the private failure-injection seam enabled (P2-42). The
# production executable links supercopy_core, so no test seam exists in the shipped binary.
# Note (P2-46): this builds the core sources twice; accepted cost for keeping the seam out of
# production binaries (small library, ~seconds of CI time).
add_library(supercopy_core_test STATIC ${CORE_SRCS})
target_include_directories(supercopy_core_test PUBLIC src)
target_link_libraries(supercopy_core_test PUBLIC
    advapi32
    shlwapi
    bcrypt
    ole32
    uuid
    winhttp
)
target_compile_definitions(supercopy_core_test PRIVATE SUPERCOPY_TEST_HOOKS)
set_property(TARGET supercopy_core_test PROPERTY MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

# Main executable
file(GLOB_RECURSE UI_SRCS
    src/ui/*.cpp
    src/ui/*.h
)

add_executable(SuperCopy WIN32
    src/main.cpp
    src/resource.rc
    ${UI_SRCS}
)

target_include_directories(SuperCopy PRIVATE src)
target_link_libraries(SuperCopy PRIVATE
    supercopy_core
    d2d1
    dwrite
    shlwapi
    advapi32
    shell32
    ole32
    bcrypt
    winhttp
    comctl32
)

set_property(TARGET SuperCopy PROPERTY MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

if(MSVC)
    # The per-monitor-v2 manifest is embedded through src/resource.rc. Disable the linker's
    # automatically generated manifest so the two RT_MANIFEST resources do not collide.
    target_link_options(SuperCopy PRIVATE "/MANIFEST:NO")
endif()

# Unit tests
enable_testing()

file(GLOB_RECURSE TEST_SRCS
    tests/*.cpp
    tests/*.h
)

add_executable(supercopy_tests
    ${TEST_SRCS}
)

target_include_directories(supercopy_tests PRIVATE src tests)
target_compile_definitions(supercopy_tests PRIVATE SUPERCOPY_TEST_HOOKS)
target_link_libraries(supercopy_tests PRIVATE
    supercopy_core_test
)

set_property(TARGET supercopy_tests PROPERTY MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

add_test(NAME CoreTests COMMAND supercopy_tests)

# Fail fast instead of hanging CI if a lifecycle/queue deadlock ever comes back (P2-21).
set_tests_properties(CoreTests PROPERTIES
    TIMEOUT 60
    LABELS "unit;core"
)
