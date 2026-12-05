import SwiftUI
import UIKit

/// Writes two PNGs of a view, `<name>-light.png` and `<name>-dark.png`, laid
/// out at an iPhone's width, into the folder `RIVER_PILOT_IOS_RENDERS` names; CI
/// sets it and keeps the folder as an artifact. A render is the real view
/// hosted off-screen, not a screenshot of the app.
@MainActor
enum RenderPreview {
    static func write(_ name: String, width: CGFloat = 393, @ViewBuilder content: () -> some View) throws {
        guard let folder = ProcessInfo.processInfo.environment["RIVER_PILOT_IOS_RENDERS"], !folder.isEmpty else { return }
        let directory = URL(fileURLWithPath: folder, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let view = content().padding(16).frame(width: width)
        for (style, suffix) in [(UIUserInterfaceStyle.light, "light"), (.dark, "dark")] {
            let controller = UIHostingController(rootView: view)
            controller.overrideUserInterfaceStyle = style
            controller.safeAreaRegions = []
            let size = controller.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude))
            let window = UIWindow(frame: CGRect(origin: .zero, size: size))
            if let scene = UIApplication.shared.connectedScenes.first as? UIWindowScene {
                window.windowScene = scene
            }
            window.overrideUserInterfaceStyle = style
            window.rootViewController = controller
            window.isHidden = false
            controller.view.frame = window.bounds
            controller.view.layoutIfNeeded()
            let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
                window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
            }
            window.isHidden = true
            guard let png = image.pngData() else { throw CocoaError(.fileWriteUnknown) }
            try png.write(to: directory.appendingPathComponent("\(name)-\(suffix).png"))
        }
    }
}
