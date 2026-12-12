#include <fstream>
#include <iostream>
#include <string>

void open_input() {
    std::string path;
    std::cin >> path;
    std::ifstream in(path.c_str());
    int id = std::stoi(path);
    std::ifstream log("/var/log/" + std::to_string(id));
}
