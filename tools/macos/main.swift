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

private final class TitleDragView: NSView {
    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2 { window?.zoom(nil) }
        else { window?.performDrag(with: event) }
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

@MainActor
private final class AppDelegate: NSObject, NSApplicationDelegate, WKNavigationDelegate,
    WKUIDelegate, WKScriptMessageHandler, NSWindowDelegate
{
    private let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1080, height: 740),
                                  styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                                  backing: .buffered, defer: false)
    private let browserContainer = NSView()
    private let status = NSTextField(labelWithString: "Open a FoxPro project or directory.")
    private var webView: WKWebView?
    private var process: Process?
    private var port: Int?
    private var panel: NSOpenPanel?
    private var formWindow: NSWindow?
    private var formBrowser: WKWebView?
    private var formPort: Int?
    private var pendingWorkspace: Workspace?
    private var launched = false
    private var workspaceRoot: URL?
    private var designerDirty = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        installMenus()
        status.translatesAutoresizingMaskIntoConstraints = false
        browserContainer.addSubview(status)
        NSLayoutConstraint.activate([
            status.centerXAnchor.constraint(equalTo: browserContainer.centerXAnchor),
            status.centerYAnchor.constraint(equalTo: browserContainer.centerYAnchor),
        ])
        window.contentView = browserContainer
        window.title = "Heritage FoxPro"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        for button in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton] {
            window.standardWindowButton(button)?.isHidden = true
        }
        window.delegate = self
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
            start(nil)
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
            guard mayDiscardDesign() else {
                sender.reply(toOpenOrPrint: .cancel)
                return
            }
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

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard mayDiscardDesign() else { return false }
        designerDirty = false
        return true
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        mayDiscardDesign() ? .terminateNow : .terminateCancel
    }

    private func mayDiscardDesign() -> Bool {
        guard designerDirty else { return true }
        let alert = NSAlert()
        alert.messageText = "Discard unsaved form changes?"
        alert.informativeText = "Save the form in the Form Designer to keep your changes."
        alert.addButton(withTitle: "Keep Editing")
        alert.addButton(withTitle: "Discard Changes")
        return alert.runModal() == .alertSecondButtonReturn
    }

    func applicationWillTerminate(_ notification: Notification) {
        stop()
    }

    private func installMenus() {
        let mainMenu = NSMenu()
        let appMenu = NSMenu()
        mainMenu.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = appMenu
        appMenu.addItem(withTitle: "About Heritage FoxPro",
                        action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)),
                        keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit Heritage FoxPro", action: #selector(NSApplication.terminate(_:)),
                        keyEquivalent: "q")

        // Keep native text editing accelerators available to WKWebView and AppKit sheets.
        let edit = NSMenu(title: "Edit")
        for (title, action, key) in [("Undo", "undo:", "z"), ("Redo", "redo:", "Z"),
                                     ("Cut", "cut:", "x"), ("Copy", "copy:", "c"),
                                     ("Paste", "paste:", "v"), ("Select All", "selectAll:", "a")] {
            edit.addItem(withTitle: title, action: NSSelectorFromString(action), keyEquivalent: key)
        }
        mainMenu.addItem(withTitle: "Edit", action: nil, keyEquivalent: "").submenu = edit
        NSApp.mainMenu = mainMenu
    }

    @objc private func openProject() {
        guard panel == nil else { return }
        let picker = NSOpenPanel()
        picker.title = "Open FoxPro Project or Directory"
        picker.prompt = "Open"
        picker.directoryURL = workspaceRoot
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
            if self.mayDiscardDesign() { self.start(workspace) }
        }
    }

    private func start(_ workspace: Workspace?) {
        stop()
        guard let executable = Bundle.main.url(forAuxiliaryExecutable: "heritage-foxpro") else {
            showError("The app bundle is missing the Heritage FoxPro executable.")
            return
        }

        let child = Process()
        let stdout = Pipe()
        child.executableURL = executable
        var arguments = ["ide"]
        if let workspace {
            arguments += ["--root", workspace.root.path]
            if let project = workspace.project { arguments += ["--open", project.path] }
            child.currentDirectoryURL = workspace.root
            workspaceRoot = workspace.root
        }
        child.arguments = arguments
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
                self.showIDE(address)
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
        designerDirty = false
        closeForm()
        if let webView {
            webView.stopLoading()
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "openProject")
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "openForm")
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "projectState")
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "windowControl")
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "editCommand")
            webView.configuration.userContentController.removeScriptMessageHandler(forName: "openDocumentation")
            browserContainer.subviews.filter { $0 is TitleDragView }.forEach { $0.removeFromSuperview() }
            webView.removeFromSuperview()
            self.webView = nil
        }
        status.stringValue = "Open a FoxPro project or directory."
        status.isHidden = false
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

    private func showIDE(_ address: URL) {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.userContentController.add(self, name: "openProject")
        config.userContentController.add(self, name: "openForm")
        config.userContentController.add(self, name: "projectState")
        config.userContentController.add(self, name: "windowControl")
        config.userContentController.add(self, name: "editCommand")
        config.userContentController.add(self, name: "openDocumentation")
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
        let drag = TitleDragView()
        drag.translatesAutoresizingMaskIntoConstraints = false
        browserContainer.addSubview(drag)
        NSLayoutConstraint.activate([
            drag.topAnchor.constraint(equalTo: browser.topAnchor),
            drag.leadingAnchor.constraint(equalTo: browser.leadingAnchor),
            drag.trailingAnchor.constraint(equalTo: browser.trailingAnchor, constant: -120),
            drag.heightAnchor.constraint(equalToConstant: 34),
        ])
        webView = browser
        status.isHidden = true
        browser.load(URLRequest(url: address))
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
        formBrowser?.configuration.userContentController.removeScriptMessageHandler(forName: "formClosed")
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
        config.userContentController.add(self, name: "formClosed")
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

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        guard webView === self.webView, frame.isMainFrame, allows(frame.request.url) else {
            completionHandler(false)
            return
        }
        let alert = NSAlert()
        alert.messageText = message
        alert.addButton(withTitle: "Discard Changes")
        alert.addButton(withTitle: "Keep Editing")
        alert.beginSheetModal(for: window) { response in
            completionHandler(response == .alertFirstButtonReturn)
        }
    }

    func userContentController(_ userContentController: WKUserContentController,
                               didReceive message: WKScriptMessage) {
        let origin = message.frameInfo.securityOrigin
        if message.name == "formClosed" {
            guard message.webView === formBrowser, message.frameInfo.isMainFrame,
                  allowsForm(message.frameInfo.request.url), origin.protocol == "http",
                  origin.host == "127.0.0.1", origin.port == formPort,
                  message.body as? String == "closed" else { return }
            closeForm()
            window.makeKeyAndOrderFront(nil)
            webView?.evaluateJavaScript("window.projectFormClosed?.()")
            return
        }
        guard let webView, message.webView === webView,
              message.frameInfo.isMainFrame, allows(message.frameInfo.request.url),
              origin.protocol == "http", origin.host == "127.0.0.1",
              (origin.port == 0 ? 80 : origin.port) == port else { return }
        if message.name == "openProject" {
            openProject()
        } else if message.name == "openForm", let address = message.body as? String,
                  let url = URL(string: address) {
            showForm(url)
        } else if message.name == "projectState", let state = message.body as? [String: Bool] {
            designerDirty = state["dirty"] == true
        } else if message.name == "editCommand", let action = message.body as? String {
            let selectors = [
                "undo": "undo:", "redo": "redo:", "cut": "cut:", "copy": "copy:",
                "paste": "paste:", "clear": "deleteBackward:", "select-all": "selectAll:",
            ]
            if let selector = selectors[action] {
                NSApp.sendAction(NSSelectorFromString(selector), to: nil, from: nil)
            }
        } else if message.name == "openDocumentation", let address = message.body as? String,
                  let url = URL(string: address), url.scheme == "https", url.host == "www.vfphelp.com",
                  url.user == nil, url.password == nil, url.port == nil, url.path.hasPrefix("/vfp9/") {
            NSWorkspace.shared.open(url)
        } else if message.name == "windowControl", let action = message.body as? String {
            switch action {
            case "minimize": window.miniaturize(nil)
            case "zoom": window.zoom(nil)
            case "close": window.performClose(nil)
            case "close-form": closeForm()
            case "quit": NSApp.terminate(nil)
            default: break
            }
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
