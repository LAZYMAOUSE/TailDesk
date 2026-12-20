import UIKit
import WebKit

/// 全螢幕 WKWebView，載入 App 內建的 web/ 客戶端（與 Host 網頁版同一份程式）。
/// 原生端只負責：全螢幕／隱藏系統手勢、震動回饋、螢幕常亮、資料保存。
final class RemoteViewController: UIViewController, WKScriptMessageHandler, WKUIDelegate, WKNavigationDelegate {
    private var webView: WKWebView!
    private let lightHaptic = UIImpactFeedbackGenerator(style: .light)
    private let mediumHaptic = UIImpactFeedbackGenerator(style: .medium)
    private let storeKey = "td.store"

    override func loadView() {
        let config = WKWebViewConfiguration()
        let controller = WKUserContentController()
        controller.add(WeakScriptHandler(self), name: "taildesk")

        // 把 UserDefaults 中保存的主機清單 / 偏好設定，在頁面載入前注入給 JS
        let stored = UserDefaults.standard.dictionary(forKey: storeKey) as? [String: String] ?? [:]
        let json = (try? JSONSerialization.data(withJSONObject: stored)).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
        controller.addUserScript(WKUserScript(
            source: "window.__tdStore = \(json);",
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))
        config.userContentController = controller
        config.allowsInlineMediaPlayback = true
        config.suppressesIncrementalRendering = false

        let wv = WKWebView(frame: .zero, configuration: config)
        wv.isOpaque = false
        wv.backgroundColor = .black
        wv.scrollView.backgroundColor = .black
        wv.scrollView.isScrollEnabled = false
        wv.scrollView.bounces = false
        wv.scrollView.contentInsetAdjustmentBehavior = .never
        wv.scrollView.pinchGestureRecognizer?.isEnabled = false
        wv.allowsBackForwardNavigationGestures = false
        wv.allowsLinkPreview = false
        wv.uiDelegate = self
        wv.navigationDelegate = self
        if #available(iOS 16.4, *) {
            wv.isInspectable = true // 可用 Mac Safari 的「開發」選單除錯
        }
        webView = wv
        view = wv
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        guard let index = Bundle.main.url(forResource: "index", withExtension: "html", subdirectory: "web") else {
            let label = UILabel()
            label.text = "找不到 web/index.html"
            label.textColor = .white
            view = label
            return
        }
        webView.loadFileURL(index, allowingReadAccessTo: index.deletingLastPathComponent())
        lightHaptic.prepare()
        mediumHaptic.prepare()
    }

    // 全螢幕、隱藏 Home 指示條、讓螢幕邊緣滑動先交給 App（避免拖曳時誤觸系統手勢）
    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge { .all }

    // MARK: - JS → 原生

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let body = message.body as? [String: Any], let cmd = body["cmd"] as? String else { return }
        switch cmd {
        case "haptic":
            if (body["arg"] as? String) == "medium" {
                mediumHaptic.impactOccurred()
            } else {
                lightHaptic.impactOccurred()
            }
        case "idle":
            // 連線中保持螢幕常亮
            UIApplication.shared.isIdleTimerDisabled = (body["arg"] as? Bool) ?? false
        case "store":
            guard let arg = body["arg"] as? [String: Any], let key = arg["key"] as? String else { return }
            var stored = UserDefaults.standard.dictionary(forKey: storeKey) as? [String: String] ?? [:]
            if let value = arg["value"] as? String {
                stored[key] = value
            } else {
                stored.removeValue(forKey: key)
            }
            UserDefaults.standard.set(stored, forKey: storeKey)
        default:
            break
        }
    }

    // MARK: - alert / confirm（WKWebView 預設不會顯示）

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        let alert = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "好", style: .default) { _ in completionHandler() })
        present(alert, animated: true)
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        let alert = UIAlertController(title: nil, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "取消", style: .cancel) { _ in completionHandler(false) })
        alert.addAction(UIAlertAction(title: "確定", style: .default) { _ in completionHandler(true) })
        present(alert, animated: true)
    }

    // 外部連結一律不在 App 內開
    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if let url = navigationAction.request.url, url.isFileURL {
            decisionHandler(.allow)
        } else {
            decisionHandler(.cancel)
        }
    }

    // WebContent 程序被系統回收時自動重新載入
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        webView.reload()
    }
}

/// 避免 WKUserContentController 強引用 ViewController 造成循環參照
private final class WeakScriptHandler: NSObject, WKScriptMessageHandler {
    weak var target: WKScriptMessageHandler?
    init(_ target: WKScriptMessageHandler) { self.target = target }
    func userContentController(_ c: WKUserContentController, didReceive message: WKScriptMessage) {
        target?.userContentController(c, didReceive: message)
    }
}
