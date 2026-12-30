import SwiftUI

@main
struct PetrosDownloadMacApp: App {
    var body: some Scene {
        WindowGroup {
            PetrosWebView()
                .frame(minWidth: 420, minHeight: 640)
        }
    }
}
