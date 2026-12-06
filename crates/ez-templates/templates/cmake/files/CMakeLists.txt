cmake_minimum_required(VERSION 3.20)
{{#if language == "cpp"}}
project({{project_name}} VERSION 0.1.0 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD {{cxx_standard}})
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(EXT cpp)
{{else}}
project({{project_name}} VERSION 0.1.0 LANGUAGES C)

set(CMAKE_C_STANDARD {{c_standard}})
set(CMAKE_C_STANDARD_REQUIRED ON)
set(EXT c)
{{/if}}
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

add_library({{project_name|snake}}_lib src/greet.${EXT})
target_include_directories({{project_name|snake}}_lib PUBLIC src)

add_executable({{project_name}} src/main.${EXT})
target_link_libraries({{project_name}} PRIVATE {{project_name|snake}}_lib)

include(CTest)
if(BUILD_TESTING)
  add_executable(test_greet tests/test_greet.${EXT})
  target_link_libraries(test_greet PRIVATE {{project_name|snake}}_lib)
  add_test(NAME greet COMMAND test_greet)
endif()
