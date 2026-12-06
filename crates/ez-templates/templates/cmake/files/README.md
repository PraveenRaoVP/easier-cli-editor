# {{project_name}}

A {{#if language == "cpp"}}C++{{cxx_standard}}{{else}}C{{c_standard}}{{/if}} project built with CMake.

```sh
cmake -B build -DCMAKE_BUILD_TYPE=Debug
cmake --build build
ctest --test-dir build --output-on-failure
./build/{{project_name}} NAME
```
