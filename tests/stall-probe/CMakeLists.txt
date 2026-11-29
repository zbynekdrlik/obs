cmake_minimum_required(VERSION 3.16)

# obs#110 (camera-box#1553): libobs's stall probe says where a slow receive / render / output frame
# went. Builds against the OBS SDK this repo's CI installs; runs under xvfb (libobs-opengl needs an
# X display).
project(stall-probe-test LANGUAGES C)

find_package(libobs REQUIRED)
find_package(Threads REQUIRED)

add_executable(stall-probe-test stall_probe_test.c)
target_link_libraries(stall-probe-test PRIVATE OBS::libobs Threads::Threads)
target_compile_options(stall-probe-test PRIVATE -Wall -Wextra -Werror)
# The probe names the slowest raw video callback by its symbol (dladdr): export the test's symbols.
set_target_properties(stall-probe-test PROPERTIES ENABLE_EXPORTS ON)
