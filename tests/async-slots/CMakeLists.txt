cmake_minimum_required(VERSION 3.16)

# obs#171: an async source's frames reach the program from persistent upload slots (glTexSubImage2D
# from the slot, no copy on the graphics thread), as pushed. Builds against the OBS SDK this repo's
# CI installs; runs under xvfb (libobs-opengl needs an X display).
project(async-slots-test LANGUAGES C)

find_package(libobs REQUIRED)
find_package(Threads REQUIRED)

add_executable(async-slots-test async_slots_test.c)
target_link_libraries(async-slots-test PRIVATE OBS::libobs Threads::Threads)
target_compile_options(async-slots-test PRIVATE -Wall -Wextra -Werror)
