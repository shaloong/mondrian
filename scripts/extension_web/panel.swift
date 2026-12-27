import AppKit
import WebKit

// Offscreen fixture. Do not attach to the user's visible desktop or Safari store.
let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let configuration = WKWebViewConfiguration()
configuration.websiteDataStore = .nonPersistent()
let panel = WKWebView(frame: NSRect(x: 0, y: 0, width: 640, height: 320), configuration: configuration)
panel.load(URLRequest(url: URL(string: CommandLine.arguments[1])!))
app.run()
