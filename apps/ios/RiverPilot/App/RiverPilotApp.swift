import RiverPilotKit
import SwiftUI

@main
struct RiverPilotApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @Environment(\.scenePhase) private var scenePhase

    init() {
        #if DEBUG
            HangWatchdog.startIfRequested()
        #endif
    }

    var body: some Scene {
        WindowGroup {
            RootView(model: delegate.model)
                .onAppear { delegate.model.start() }
                .onOpenURL { delegate.model.handle(url: $0) }
                .onChange(of: scenePhase) { _, phase in
                    if phase == .active { delegate.model.foregrounded() }
                    if phase == .background { delegate.model.backgrounded() }
                }
        }
    }
}

final class AppDelegate: NSObject, UIApplicationDelegate {
    let model = AppModel()
}
