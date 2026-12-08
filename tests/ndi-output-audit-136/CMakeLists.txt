# obs#136 (strih-snv 2.12.2026): the main NDI output's audio side of the 5 s audit line
# (vendor/distroav/src/ndi-output-audit.h), the pure counters the audio thread and the line share.
cmake_minimum_required(VERSION 3.16)
project(ndi-output-audit-test C)

add_executable(ndi-output-audit ndi_output_audit.c)
target_include_directories(ndi-output-audit PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/../../vendor/distroav/src
						   ${CMAKE_CURRENT_SOURCE_DIR}/../../vendor/obs-studio/libobs)
target_compile_options(ndi-output-audit PRIVATE -Wall -Wextra -Werror)
