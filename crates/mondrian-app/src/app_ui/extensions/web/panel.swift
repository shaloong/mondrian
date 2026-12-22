// One ephemeral offscreen page per supervised panel. Only the editor writes
// requests. The document and executable script are assembled by the host.
import AppKit
import WebKit

private struct Request: Decodable {
    let size: [Int]?
    let document: String?
    let bridge: String?
    let guest: String?
    let guest_input: GuestInput?
    let probe: Bool?
    let update: String?
    let click: [[Double]]?
}

private struct GuestInput: Codable {
    let kind: String
    let id: UInt32
    let value: String?
    let checked: Bool?
    let option: UInt32?
}

private final class Panel: NSObject, WKNavigationDelegate {
    private let view: WKWebView
    private enum Phase { case waiting, loading, active }
    private var phase = Phase.waiting
    private let world = WKContentWorld.world(name: "mondrian.host")
    private var initialBridge: String?
    private var initialGuest: String?
    private var dynamic = false
    private var pressure: DispatchSourceMemoryPressure?

    init(configuration: WKWebViewConfiguration) {
        view = WKWebView(frame: .zero, configuration: configuration)
        super.init()
        view.navigationDelegate = self
        // WebContent is a system-managed process. Retire dynamic sessions
        // on OS memory pressure even when no project rendering is occurring.
        let monitor = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: .main)
        monitor.setEventHandler { [weak self] in
            if self?.dynamic == true { exit(1) }
        }
        monitor.resume()
        pressure = monitor
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        exit(1)
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        let allowed = phase == .loading && action.targetFrame?.isMainFrame == true
            && action.request.url?.absoluteString == "about:blank"
        if allowed { phase = .active }
        decisionHandler(allowed ? .allow : .cancel)
    }

    // The parent allows one request at a time. Keep the main run loop free
    // while idle so a WebContent exit is observable even with stdin open.
    func receive() {
        DispatchQueue.global(qos: .userInitiated).async {
            guard let line = readLine() else { exit(0) }
            guard let request = try? JSONDecoder().decode(Request.self, from: Data(line.utf8))
            else { exit(1) }
            DispatchQueue.main.async { self.perform(request) }
        }
    }

    private func perform(_ request: Request) {
        guard (request.document != nil) == (phase == .waiting),
              (request.bridge != nil) == (phase == .waiting),
              request.guest == nil || phase == .waiting else { exit(1) }
        if let force = request.probe {
            guard dynamic, phase == .active, request.size == nil, request.click == nil,
                  request.update == nil else { exit(1) }
            view.evaluateJavaScript("window.takeDirty()", in: nil, in: world) { outcome in
                guard case let .success(result) = outcome, let dirty = result as? Bool else { exit(1) }
                if force || dirty { self.layout("") } else { self.reply(Data()) }
            }
            return
        }
        if let input = request.guest_input {
            guard dynamic, phase == .active, request.size == nil, request.click == nil,
                  request.update == nil, let data = try? JSONEncoder().encode(input) else { exit(1) }
            let argument = String(decoding: data, as: UTF8.self)
            view.evaluateJavaScript("window.guestInput(\(argument))", in: nil, in: world) { outcome in
                guard case let .success(result) = outcome, let text = result as? String,
                      text.isEmpty else { exit(1) }
                self.reply(Data())
            }
            return
        }
        switch (request.size, request.click) {
        case let (.some(size), nil):
            guard size.count == 2, size.allSatisfy({ (1...4096).contains($0) }),
                  size[0] * size[1] <= 4_194_304 else { exit(1) }
            view.setFrameSize(NSSize(width: size[0], height: size[1]))
            if let html = request.document, let bridge = request.bridge, request.update == nil {
                initialBridge = bridge
                initialGuest = request.guest
                dynamic = request.guest != nil
                phase = .loading
                view.loadHTMLString(html, baseURL: nil)
            } else if let update = request.update, request.document == nil,
                      let data = try? JSONEncoder().encode(update) {
                layout("window.refresh(\(String(decoding: data, as: UTF8.self)));")
            } else { exit(1) }
        case let (nil, .some(points)):
            guard points.count == 2, points.allSatisfy({ $0.count == 2 }),
                  let data = try? JSONEncoder().encode(points) else { exit(1) }
            let argument = String(decoding: data, as: UTF8.self)
            view.evaluateJavaScript("window.activate(\(argument))", in: nil, in: world) { outcome in
                guard case let .success(result) = outcome, let command = result as? String else { exit(1) }
                self.reply(Data(command.utf8))
            }
        default:
            exit(1)
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let bridge = initialBridge else { exit(1) }
        initialBridge = nil
        phase = .active
        if let guest = initialGuest {
            initialGuest = nil
            view.evaluateJavaScript(bridge + "\n;void 0", in: nil, in: world) { outcome in
                guard case .success = outcome else { exit(1) }
                self.view.evaluateJavaScript(guest + "\n;void 0", in: nil, in: .page) { result in
                    guard case .success = result else { exit(1) }
                    self.layout("")
                }
            }
        } else {
            layout(bridge + ";")
        }
    }

    private func layout(_ update: String) {
        // Hidden WebKit pages can suspend animation frames. The static DOM
        // is built synchronously; querying button rectangles forces layout.
        view.evaluateJavaScript(update + "JSON.stringify(window.panelButtons())", in: nil, in: world) { outcome in
            guard case let .success(result) = outcome, let layout = result as? String else { exit(1) }
            self.capture(Data(layout.utf8))
        }
    }

    private func capture(_ layout: Data) {
        let width = Int(view.bounds.width)
        let height = Int(view.bounds.height)
        // WKSnapshotConfiguration takes points and rounds down. Round the
        // capture rect outwards, leaving the CSS viewport untouched. Crop
        // right and bottom padding instead of stretching odd-sized images.
        let scale = NSScreen.main?.backingScaleFactor ?? 1
        let paddedWidth = ceil(CGFloat(width) / scale) * scale
        let paddedHeight = ceil(CGFloat(height) / scale) * scale
        let options = WKSnapshotConfiguration()
        options.rect = CGRect(x: 0, y: 0, width: paddedWidth, height: paddedHeight)
        options.snapshotWidth = NSNumber(value: paddedWidth / scale)
        view.takeSnapshot(with: options) { image, error in
            guard error == nil,
                  let cg = image?.cgImage(forProposedRect: nil, context: nil, hints: nil),
                  cg.width == Int(paddedWidth), cg.height == Int(paddedHeight),
                  let space = CGColorSpace(name: CGColorSpace.sRGB) else { exit(1) }
            let format = CGBitmapInfo.byteOrder32Little.rawValue
                | CGImageAlphaInfo.premultipliedFirst.rawValue
            var pixels = Data(count: width * height * 4)
            pixels.withUnsafeMutableBytes { bytes in
                guard let context = CGContext(data: bytes.baseAddress, width: width, height: height,
                    bitsPerComponent: 8, bytesPerRow: width * 4, space: space, bitmapInfo: format)
                else { exit(1) }
                context.draw(cg, in: CGRect(x: 0, y: CGFloat(height) - paddedHeight,
                                            width: paddedWidth, height: paddedHeight))
            }
            self.reply(pixels, layout: layout)
        }
    }

    private func reply(_ data: Data, layout: Data = Data()) {
        let sizes = [UInt32(data.count).littleEndian, UInt32(layout.count).littleEndian]
        let output = FileHandle.standardOutput
        output.write(Data("MWP3".utf8))
        sizes.withUnsafeBytes { output.write(Data($0)) }
        output.write(layout)
        output.write(data)
        receive()
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let configuration = WKWebViewConfiguration()
configuration.websiteDataStore = .nonPersistent()
// The WebContent networking service can outlive the launching process's
// Seatbelt context. Use the public WebKit security mode as a separate layer.
guard #available(macOS 13.0, *) else { exit(1) }
configuration.defaultWebpagePreferences.isLockdownModeEnabled = true
guard configuration.defaultWebpagePreferences.isLockdownModeEnabled else { exit(1) }
let rules = #"[{"trigger":{"url-filter":".*"},"action":{"type":"block"}}]"#
let directory = URL(fileURLWithPath: FileManager.default.currentDirectoryPath, isDirectory: true)
guard let store = WKContentRuleListStore(url: directory) else { exit(1) }
private var panel: Panel?
store.compileContentRuleList(forIdentifier: "BlockResources", encodedContentRuleList: rules) { list, error in
    guard let list, error == nil else { exit(1) }
    configuration.userContentController.add(list)
    let instance = Panel(configuration: configuration)
    panel = instance
    FileHandle.standardOutput.write(Data("MXP2\u{6}web-ui".utf8))
    instance.receive()
}
app.run()
