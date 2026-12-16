cmake_minimum_required(VERSION 3.16)

# obs#155: libobs's aux senders' pass runs once a graphics tick, after the program and with no
# display, and the scene it draws renders. Builds against the OBS SDK this repo's CI installs; runs
# under xvfb (libobs-opengl needs an X display).
project(aux-pass-test LANGUAGES C)

find_package(libobs REQUIRED)

add_executable(aux-pass-test aux_pass_test.c)
target_link_libraries(aux-pass-test PRIVATE OBS::libobs)
target_compile_options(aux-pass-test PRIVATE -Wall -Wextra -Werror)
