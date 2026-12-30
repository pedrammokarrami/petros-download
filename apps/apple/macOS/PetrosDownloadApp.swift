import SwiftUI

@main
struct PetrosDownloadMacApp: App {
    var body: some Scene {
        WindowGroup("Petros Download 1.0") {
            PetrosWebView()
                .frame(minWidth: 420, minHeight: 640)
                .preferredColorScheme(.dark)
        }
        .defaultSize(width: 1180, height: 820)
    }
}
