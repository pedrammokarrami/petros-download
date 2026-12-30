import SwiftUI

@main
struct PetrosDownloadiOSApp: App {
    var body: some Scene {
        WindowGroup {
            PetrosWebView()
                .preferredColorScheme(.dark)
        }
    }
}
