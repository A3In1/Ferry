import SwiftUI

@main
struct FerryApp: App {
    @State private var model = AppModel()
    @Environment(\.scenePhase) private var phase

    init() {
        LongSend.register()
    }

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environment(model)
                .onOpenURL { model.open($0) }
        }
        .onChange(of: phase) { _, now in
            switch now {
            case .active: model.foreground()
            case .background: model.background()
            default: break
            }
        }
    }
}
