cmake_minimum_required(VERSION 3.16)

# obs#192: an output keeps the real distance of its first sound to its first picture, in its packets,
# in the output-start-offset line and in a Hybrid MP4 file. Builds against the OBS SDK this repo's CI installs; runs under
# xvfb (libobs-opengl).
project(output-start-offset-test LANGUAGES C)

find_package(libobs REQUIRED)
find_package(Threads REQUIRED)

set(OUTPUTS ${CMAKE_CURRENT_SOURCE_DIR}/../../vendor/obs-studio/plugins/obs-outputs)
# the real muxer, as vendored: its own warnings are not this test's
add_library(mp4-mux OBJECT ${OUTPUTS}/mp4-mux.c ${OUTPUTS}/rtmp-av1.c ${OUTPUTS}/rtmp-hevc.c)
target_link_libraries(mp4-mux PRIVATE OBS::libobs)

add_executable(output-start-offset-test output_start_offset_test.c $<TARGET_OBJECTS:mp4-mux>)
target_include_directories(output-start-offset-test PRIVATE ${OUTPUTS})
target_link_libraries(output-start-offset-test PRIVATE OBS::libobs Threads::Threads)
target_compile_options(output-start-offset-test PRIVATE -Wall -Wextra -Werror)
