import AppKit
import UniformTypeIdentifiers
import WebKit

private let projectType = UTType(importedAs: "dev.heritageware.foxpro.project", conformingTo: .data)

private struct Workspace {
    let root: URL
    let project: URL?

    init?(root: String? = nil, project: String? = nil) {
        let projectURL = project.map { URL(fileURLWithPath: $0).standardizedFileURL }
        if let projectURL {
            var isDirectory: ObjCBool = false
            guard project?.hasPrefix("/") == true,
                  projectURL.pathExtension.lowercased() == "pjx",
                  FileManager.default.fileExists(atPath: projectURL.path, isDirectory: &isDirectory),
                  !isDirectory.boolValue else { return nil }
        }

        guard let rootURL = root.map({ URL(fileURLWithPath: $0, isDirectory: true).standardizedFileURL })
            ?? projectURL?.deletingLastPathComponent() else { return nil }
        var isDirectory: ObjCBool = false
        guard FileManager.default.fileExists(atPath: rootURL.path, isDirectory: &isDirectory),
              isDirectory.boolValue else { return nil }

        self.root = rootURL
        self.project = projectURL
    }

    init?(selection: URL) {
        var isDirectory: ObjCBool = false
        guard selection.isFileURL,
              FileManager.default.fileExists(atPath: selection.path, isDirectory: &isDirectory)
        else { return nil }
        self.init(root: isDirectory.boolValue ? selection.path : nil,
                  project: isDirectory.boolValue ? nil : selection.path)
    }
}

private func loopbackOrigin(_ url: URL) -> URLComponents? {
    guard let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
          parts.scheme == "http", parts.percentEncodedHost == "127.0.0.1",
          parts.user == nil, parts.password == nil,
          (1...65535).contains(parts.port ?? 80) else { return nil }
    return parts
}

private func readStartupURL(from output: FileHandle) -> URL? {
    var line = Data()
    while true {
        let chunk = output.availableData
        guard !chunk.isEmpty else { return nil }
        let end = chunk.firstIndex(of: 0x0A) ?? chunk.endIndex
        guard line.count + end <= 4096 else { return nil }
        line.append(chunk.prefix(end))
        if end != chunk.endIndex {
            guard let address = String(data: line, encoding: .utf8),
                  let url = URL(string: address),
                  loopbackOrigin(url)?.port != nil else { return nil }
            return url
        }
    }
}

@MainActor
private final class AppDelegate: NSObject, NSApplicationDelegate, WKNavigationDelegate,
    WKUIDelegate, WKScriptMessageHandler
{
    private let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1080, height: 740),
                                  styleMask: [.titled, .closable, .miniaturizable, .resizable],
                                  backing: .buffered, defer: false)
    private let browserContainer = NSView()
    private let status = NSTextField(labelWithString: "Open a FoxPro project or directory.")
    private lazy var back = NSButton(title: "Back", target: self, action: #selector(goBack))
    private var webView: WKWebView?
    private var backObservation: NSKeyValueObservation?
    private var process: Process?
    private var port: Int?
    private var panel: NSOpenPanel?
    private var formWindow: NSWindow?
    private var formBrowser: WKWebView?
    private var formPort: Int?
    private var pendingWorkspace: Workspace?
    private var launched = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        installMenus()
        let controls = NSStackView(views: [back, status])
        controls.edgeInsets = NSEdgeInsets(top: 4, left: 10, bottom: 4, right: 10)
        status.setContentHuggingPriority(.defaultLow, for: .horizontal)
        back.isEnabled = false
        let content = NSStackView(views: [controls, browserContainer])
        content.orientation = .vertical
        content.alignment = .width
        content.spacing = 0
        browserContainer.setContentHuggingPriority(.defaultLow, for: .vertical)
        controls.setContentHuggingPriority(.defaultHigh, for: .vertical)
        window.contentView = content
        window.title = "Heritage FoxPro"
        window.minSize = NSSize(width: 520, height: 360)
        window.isReleasedWhenClosed = false
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        launched = true

        if let workspace = pendingWorkspace {
            pendingWorkspace = nil
            start(workspace)
            return
        }
        let arguments = CommandLine.arguments.dropFirst().filter { !$0.hasPrefix("-psn_") }
        var root: String?
        var project: String?
        var remaining = arguments.makeIterator()
        while let option = remaining.next() {
            guard let value = remaining.next() else {
                showError("Use --root with a directory or --open with an absolute .pjx path.")
                return
            }
            switch option {
            case "--root": root = value
            case "--open": project = value
            default:
                showError("Unknown launch option: \(option)")
                return
            }
        }
        if arguments.isEmpty {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.process == nil else { return }
                self.openProject()
            }
        } else if let workspace = Workspace(root: root, project: project) {
            start(workspace)
        } else {
            showError("The specified directory or project could not be opened.")
        }
    }

    func application(_ sender: NSApplication, openFiles filenames: [String]) {
        guard let workspace = filenames.lazy.compactMap({
            Workspace(selection: URL(fileURLWithPath: $0))
        }).first else {
            sender.reply(toOpenOrPrint: .failure)
            return
        }
        if launched {
            panel?.cancel(nil)
            start(workspace)
        } else {
            pendingWorkspace = workspace
        }
        sender.reply(toOpenOrPrint: .success)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    func applicationWillTerminate(_ notification: Notification) {
        stop()
    }

    private func installMenus() {
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About Heritage FoxPro",
                        action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)),
                        keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit Heritage FoxPro",
                        action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")

        let fileMenu = NSMenu(title: "File")
        let open = fileMenu.addItem(withTitle: "Open…", action: #selector(openProject),
                                    keyEquivalent: "o")
        open.target = self
        fileMenu.addItem(withTitle: "Close Window", action: #selector(NSWindow.performClose(_:)),
                         keyEquivalent: "w")

        let mainMenu = NSMenu()
        mainMenu.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = appMenu
        mainMenu.addItem(withTitle: "File", action: nil, keyEquivalent: "").submenu = fileMenu
        NSApp.mainMenu = mainMenu
    }

    @objc private func openProject() {
        guard panel == nil else { return }
        let picker = NSOpenPanel()
        picker.title = "Open FoxPro Project or Directory"
        picker.prompt = "Open"
        picker.canChooseFiles = true
        picker.canChooseDirectories = true
        picker.allowedContentTypes = [projectType, UTType(filenameExtension: "pjx") ?? projectType]
        panel = picker
        picker.beginSheetModal(for: window) { [weak self] response in
            guard let self else { return }
            self.panel = nil
            guard response == .OK, let selection = picker.url else { return }
            guard let workspace = Workspace(selection: selection) else {
                self.showError("The selected directory or project could not be opened.")
                return
            }
            self.start(workspace)
        }
    }

    private func start(_ workspace: Workspace) {
        stop()
        guard let executable = Bundle.main.url(forAuxiliaryExecutable: "heritage-foxpro") else {
            showError("The app bundle is missing the Heritage FoxPro executable.")
            return
        }

        let child = Process()
        let stdout = Pipe()
        child.executableURL = executable
        var arguments = ["ide", "--root", workspace.root.path]
        if let project = workspace.project { arguments += ["--open", project.path] }
        child.arguments = arguments
        child.currentDirectoryURL = workspace.root
        child.standardOutput = stdout
        child.standardInput = FileHandle.nullDevice
        child.terminationHandler = { [weak self] exited in
            DispatchQueue.main.async {
                self?.fail(exited, "The IDE process exited (status \(exited.terminationStatus)).")
            }
        }
        do {
            try child.run()
        } catch {
            showError("The IDE could not start. \(error.localizedDescription)")
            return
        }
        process = child
        status.stringValue = "Starting the IDE…"

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let address = readStartupURL(from: stdout.fileHandleForReading)
            DispatchQueue.main.async {
                guard let self, self.process === child else { return }
                guard let address, let port = loopbackOrigin(address)?.port else {
                    self.fail(child, "The IDE did not provide a valid IPv4 loopback address.")
                    return
                }
                self.port = port
                self.showIDE(address, workspace: workspace)
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 15) { [weak self] in
            guard let self, self.process === child, self.port == nil else { return }
            self.fail(child, "The IDE did not start within 15 seconds.")
        }
    }

    private func stop() {
        let child = process
        process = nil
        port = nil
        backObservation = nil
        closeForm()
        if let webView {
            webView.stopLoading()
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "openProject")
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "openForm")
            webView.removeFromSuperview()
            self.webView = nil
        }
        back.isEnabled = false
        status.stringValue = "Open a FoxPro project or directory."
        if let child, child.isRunning { child.terminate() }
    }

    private func fail(_ child: Process, _ reason: String) {
        guard process === child else { return }
        stop()
        showError(reason)
    }

    private func showError(_ reason: String) {
        if panel != nil {
            status.stringValue = reason
            return
        }
        let alert = NSAlert()
        alert.messageText = "Heritage FoxPro"
        alert.informativeText = reason
        alert.alertStyle = .warning
        alert.beginSheetModal(for: window)
    }

    private func showIDE(_ address: URL, workspace: Workspace) {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.userContentController.add(self, name: "openProject")
        config.userContentController.add(self, name: "openForm")
        let browser = WKWebView(frame: .zero, configuration: config)
        browser.navigationDelegate = self
        browser.uiDelegate = self
        browser.translatesAutoresizingMaskIntoConstraints = false
        browserContainer.addSubview(browser)
        NSLayoutConstraint.activate([
            browser.topAnchor.constraint(equalTo: browserContainer.topAnchor),
            browser.bottomAnchor.constraint(equalTo: browserContainer.bottomAnchor),
            browser.leadingAnchor.constraint(equalTo: browserContainer.leadingAnchor),
            browser.trailingAnchor.constraint(equalTo: browserContainer.trailingAnchor),
        ])
        webView = browser
        backObservation = browser.observe(\.canGoBack) { [weak self] observed, _ in
            DispatchQueue.main.async {
                guard let self, self.webView === observed else { return }
                self.back.isEnabled = observed.canGoBack
            }
        }
        status.stringValue = (workspace.project ?? workspace.root).lastPathComponent
        browser.load(URLRequest(url: address))
    }

    @objc private func goBack() {
        webView?.goBack()
    }

    private func allows(_ url: URL?) -> Bool {
        guard let url, let parts = loopbackOrigin(url), let port else { return false }
        return (parts.port ?? 80) == port
    }

    private func allowsForm(_ url: URL?) -> Bool {
        guard let url, let parts = loopbackOrigin(url), let formPort else { return false }
        return parts.port == formPort
    }

    private func closeForm() {
        formBrowser?.stopLoading()
        formWindow?.close()
        formWindow = nil
        formBrowser = nil
        formPort = nil
    }

    private func showForm(_ url: URL) {
        guard let parts = loopbackOrigin(url), let port = parts.port, port != self.port,
              parts.path == "/", parts.query == nil, parts.fragment == nil else { return }
        closeForm()
        formPort = port
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        let browser = WKWebView(frame: .zero, configuration: config)
        browser.navigationDelegate = self
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 520),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable],
                              backing: .buffered, defer: false)
        window.title = "FoxPro Form"
        window.isReleasedWhenClosed = false
        window.contentView = browser
        formBrowser = browser
        formWindow = window
        window.center()
        window.makeKeyAndOrderFront(nil)
        browser.load(URLRequest(url: url))
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        let allowed = (webView === self.webView && allows(action.request.url)
            && (action.targetFrame != nil || action.sourceFrame.isMainFrame))
            || (webView === formBrowser && action.targetFrame?.isMainFrame == true
                && allowsForm(action.request.url))
        decisionHandler(allowed ? .allow : .cancel)
    }

    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        let allowed = (webView === self.webView && allows(response.response.url))
            || (webView === formBrowser && allowsForm(response.response.url))
        decisionHandler(allowed ? .allow : .cancel)
    }

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        if webView === self.webView, action.targetFrame == nil, action.sourceFrame.isMainFrame,
           allows(action.sourceFrame.request.url), allows(action.request.url) {
            webView.load(action.request)
        }
        return nil
    }

    func userContentController(_ userContentController: WKUserContentController,
                               didReceive message: WKScriptMessage) {
        let origin = message.frameInfo.securityOrigin
        guard let webView, message.webView === webView,
              message.frameInfo.isMainFrame, allows(message.frameInfo.request.url),
              origin.protocol == "http", origin.host == "127.0.0.1",
              (origin.port == 0 ? 80 : origin.port) == port else { return }
        if message.name == "openProject" {
            openProject()
        } else if message.name == "openForm", let address = message.body as? String,
                  let url = URL(string: address) {
            showForm(url)
        }
    }
}

@main
private enum HeritageFoxPro {
    @MainActor
    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(.regular)
        withExtendedLifetime(delegate) { app.run() }
    }
}
