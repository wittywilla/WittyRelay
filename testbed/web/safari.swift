// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors
// safari <page address> <script file> <arguments as JSON>: runs the script in this Mac's own WebKit, the engine Safari
// has, without a window, and prints what it returns.
import AppKit
import WebKit

final class Page: NSObject, WKNavigationDelegate {
  let view = WKWebView(frame: .init(x: 0, y: 0, width: 800, height: 600), configuration: {
    let c = WKWebViewConfiguration()
    c.websiteDataStore = .nonPersistent()
    c.mediaTypesRequiringUserActionForPlayback = .all
    return c
  }())
  func webView(_ v: WKWebView, didFinish _: WKNavigation!) {
    let script = try! String(contentsOfFile: CommandLine.arguments[2], encoding: .utf8)
    let given = try! JSONSerialization.jsonObject(with: Data(CommandLine.arguments[3].utf8))
    v.callAsyncJavaScript(script, arguments: ["A": given], in: nil, in: .page) { r in
      switch r {
      case .success(let said): print((said as? [String])?.joined(separator: "\n") ?? String(describing: said)); exit(0)
      case .failure(let e): print("FAILED", (e as NSError).userInfo); exit(1)
      }
    }
  }
  func webView(_ v: WKWebView, didFailProvisionalNavigation _: WKNavigation!, withError e: Error) { print("FAILED", e); exit(1) }
}
NSApplication.shared.setActivationPolicy(.prohibited)
let page = Page()
page.view.navigationDelegate = page
page.view.load(URLRequest(url: URL(string: CommandLine.arguments[1])!))
DispatchQueue.main.asyncAfter(deadline: .now() + 90) { print("time up"); exit(1) }
NSApplication.shared.run()
