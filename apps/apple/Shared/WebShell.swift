import SwiftUI
import WebKit

struct PetrosWebView: View {
    var body: some View {
        WebViewContainer()
            .ignoresSafeArea()
            .background(Color(red: 7 / 255, green: 8 / 255, blue: 11 / 255))
    }
}

#if os(iOS)
struct WebViewContainer: UIViewRepresentable {
    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.allowsInlineMediaPlayback = true
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.isOpaque = false
        view.backgroundColor = UIColor(red: 7 / 255, green: 8 / 255, blue: 11 / 255, alpha: 1)
        view.scrollView.backgroundColor = UIColor(red: 7 / 255, green: 8 / 255, blue: 11 / 255, alpha: 1)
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
        view.underPageBackgroundColor = NSColor(red: 7 / 255, green: 8 / 255, blue: 11 / 255, alpha: 1)
        view.allowsBackForwardNavigationGestures = true
        view.load(URLRequest(url: URL(string: "https://aipetros.xyz/petros-download/")!))
        return view
    }

    func updateNSView(_ view: WKWebView, context: Context) {}
}
#endif
