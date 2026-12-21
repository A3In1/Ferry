import BackgroundTasks
import Foundation

/// P7.2: a long send keeps running after the person leaves Ferry, with the system's progress
/// display, through a continued-processing task (iOS 26). If iOS declines, the send runs while
/// Ferry is open and anything unsent waits in the queue.
@MainActor
final class LongSend {
    private static let prefix = "dev.ferry.ios.send."
    private static var live: [String: LongSend] = [:]
    private var task: BGContinuedProcessingTask?
    private var done = false
    private let id: String

    private init(id: String) { self.id = id }

    /// Once at launch: the handler for every `dev.ferry.ios.send.*` request.
    nonisolated static func register() {
        BGTaskScheduler.shared.register(forTaskWithIdentifier: prefix + "*", using: .main) { task in
            guard let task = task as? BGContinuedProcessingTask else { return task.setTaskCompleted(success: false) }
            MainActor.assumeIsolated {
                let id = String(task.identifier.dropFirst(prefix.count))
                guard let s = live[id], !s.done else { return task.setTaskCompleted(success: true) }
                s.task = task
                task.progress.totalUnitCount = 1000
                task.expirationHandler = { task.setTaskCompleted(success: false) }
            }
        }
    }

    /// Asks iOS to keep this send going in the background; nil if it can't.
    static func start(id: String, title: String) -> LongSend? {
        let req = BGContinuedProcessingTaskRequest(identifier: prefix + id, title: title, subtitle: "Ferry")
        req.strategy = .fail
        do {
            try BGTaskScheduler.shared.submit(req)
        } catch {
            return nil
        }
        let s = LongSend(id: id)
        live[id] = s
        return s
    }

    static func progress(id: String, fraction: Double) {
        live[id]?.task?.progress.completedUnitCount = Int64(min(max(fraction, 0), 1) * 1000)
    }

    func finish() {
        done = true
        task?.setTaskCompleted(success: true)
        Self.live[id] = nil
    }
}
