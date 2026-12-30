#include "webview/webview.h"

#include <exception>
#include <iostream>

#ifdef _WIN32
#include <windows.h>
int WINAPI WinMain(HINSTANCE, HINSTANCE, LPSTR, int) {
#else
int main() {
#endif
    try {
        webview::webview window(true, nullptr);
        window.set_title("Petros Download 1.0");
        window.set_size(1180, 820, WEBVIEW_HINT_NONE);
        window.set_size(380, 620, WEBVIEW_HINT_MIN);
        window.navigate("https://aipetros.xyz/petros-download/");
        window.run();
        return 0;
    } catch (const std::exception &error) {
        std::cerr << "Petros Download failed to start: " << error.what() << std::endl;
        return 1;
    }
}
