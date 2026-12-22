import RiverPilotKit
import SwiftUI

extension EnvironmentValues {
    /// Whether this view's hosting tab in `RootView` is currently selected and visible.
    /// Inactive tabs kept alive in `RootView`'s lazy `ZStack` have `isTabActive == false` so
    /// hidden pages never mark unseen replies read, hold live transcript subscriptions, or fire view events.
    @Entry var isTabActive: Bool = true
}

private struct ScreenReportModifier: ViewModifier {
    let screen: UsageEvent.Screen
    let model: AppModel
    @Environment(\.isTabActive) private var isTabActive
    @State private var reportedWhileActive = false

    func body(content: Content) -> some View {
        content
            .onAppear {
                if isTabActive {
                    reportedWhileActive = true
                    model.usage.track(.viewOpened(screen))
                }
            }
            .onChange(of: isTabActive) { _, active in
                if active, !reportedWhileActive {
                    reportedWhileActive = true
                    model.usage.track(.viewOpened(screen))
                } else if !active {
                    reportedWhileActive = false
                }
            }
    }
}

extension View {
    /// Tells usage analytics this page was shown, which they drop in a build
    /// that names no project. A page is named by what it is, never by what it shows.
    func reportsScreen(_ screen: UsageEvent.Screen, to model: AppModel) -> some View {
        modifier(ScreenReportModifier(screen: screen, model: model))
    }
}
