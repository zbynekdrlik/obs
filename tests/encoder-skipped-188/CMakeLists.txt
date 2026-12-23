cmake_minimum_required(VERSION 3.16)

# obs#188: the program-render-audit line counts the frames skipped because an encoder was late, on the
# main mix and on a GPU-rescale mix. Builds against the OBS SDK this repo's CI installs; runs under
# xvfb (libobs-opengl).
project(encoder-skipped-test LANGUAGES C)

find_package(libobs REQUIRED)
find_package(Threads REQUIRED)

add_executable(encoder-skipped-test encoder_skipped_test.c)
target_link_libraries(encoder-skipped-test PRIVATE OBS::libobs Threads::Threads)
target_compile_options(encoder-skipped-test PRIVATE -Wall -Wextra -Werror)
