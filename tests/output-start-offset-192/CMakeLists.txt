cmake_minimum_required(VERSION 3.16)

# obs#192: the output-start-offset line says how far an output moved its sound against its picture
# when it set both to 0. Builds against the OBS SDK this repo's CI installs; runs under
# xvfb (libobs-opengl).
project(output-start-offset-test LANGUAGES C)

find_package(libobs REQUIRED)
find_package(Threads REQUIRED)

add_executable(output-start-offset-test output_start_offset_test.c)
target_link_libraries(output-start-offset-test PRIVATE OBS::libobs Threads::Threads)
target_compile_options(output-start-offset-test PRIVATE -Wall -Wextra -Werror)
