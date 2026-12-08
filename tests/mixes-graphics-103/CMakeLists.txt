cmake_minimum_required(VERSION 3.16)

# obs#103 (stream-snv 7.12.2026): a GPU-encode start/stop holds the graphics lock ~30-35 ms; the
# graphics thread must not wait for it while it holds obs->video.mixes_mutex (the audio thread's
# lock). Builds against the OBS SDK this repo's CI installs; runs under xvfb (libobs-opengl).
project(mixes-graphics-test LANGUAGES C)

find_package(libobs REQUIRED)
find_package(Threads REQUIRED)

add_executable(mixes-graphics-test mixes_graphics_test.c)
target_link_libraries(mixes-graphics-test PRIVATE OBS::libobs Threads::Threads)
target_compile_options(mixes-graphics-test PRIVATE -Wall -Wextra -Werror)
