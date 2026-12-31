cmake_minimum_required(VERSION 3.24)
project(launcher_mpq LANGUAGES C CXX)

include(FetchContent)
set(STORM_UNICODE ON)
set(STORM_SKIP_INSTALL ON)
set(STORM_USE_BUNDLED_LIBRARIES ON)
FetchContent_Declare(stormlib
    URL https://codeload.github.com/ladislav-zezula/StormLib/zip/44ebfbfc109d76e2a85bbd5d8b0c949df7e65c6f
    URL_HASH SHA256=f41099372958a149134751090047105d75020f5c0ad0003505151b4b5d6c2fac)
FetchContent_MakeAvailable(stormlib)
target_sources(storm PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/copy_member.cpp")
target_include_directories(storm PRIVATE "${stormlib_SOURCE_DIR}/src")
set_property(TARGET storm PROPERTY MSVC_RUNTIME_LIBRARY "MultiThreaded")
