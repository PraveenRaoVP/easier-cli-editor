#include <iostream>

#include "greet.hpp"

int main() {
    if (greeting("ez") != "Hello, ez!") {
        std::cerr << "unexpected greeting: " << greeting("ez") << '\n';
        return 1;
    }
    return 0;
}
