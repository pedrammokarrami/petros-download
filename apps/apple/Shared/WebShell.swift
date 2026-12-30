import SwiftUI
import WebKit

struct PetrosWebView: View {
    var body: some View {
        WebViewContainer()
            .ignoresSafeArea()
    }
}

#if os(iOS)
struct WebViewContainer: UIViewRepresentable {
    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.allowsInlineMediaPlayback = true
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.allowsBackForwardNavigationGestures = true
        view.load(URLRequest(url: URL(string: "https://aipetros.xyz/petros-download/")!))
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {}
}
#elseif os(macOS)
struct WebViewContainer: NSViewRepresentable {
    func makeNSView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.allowsBackForwardNavigationGestures = true
        view.load(URLRequest(url: URL(string: "https://aipetros.xyz/petros-download/")!))
        return view
    }

    func updateNSView(_ view: WKWebView, context: Context) {}
}
#endif
