import AppKit
import Foundation

let executable = URL(fileURLWithPath: CommandLine.arguments[1]).resolvingSymlinksInPath().path

func report(_ value: [String: Any]) {
    let data = try! JSONSerialization.data(withJSONObject: value)
    FileHandle.standardOutput.write(data + Data([10]))
}

func check(_ application: NSRunningApplication) {
    if application.executableURL?.resolvingSymlinksInPath().path == executable {
        report(["violation": "Desktop test app became the active macOS application", "pid": application.processIdentifier])
    }
}

NSWorkspace.shared.notificationCenter.addObserver(
    forName: NSWorkspace.didActivateApplicationNotification,
    object: nil,
    queue: .main
) { notification in
    if let application = notification.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication {
        check(application)
    }
}
if let application = NSWorkspace.shared.frontmostApplication {
    check(application)
}
report(["ready": true])
RunLoop.main.run()
