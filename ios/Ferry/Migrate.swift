import Contacts
import CryptoKit
import EventKit
import FerryCore
import Foundation
import Photos
import SwiftUI

/// P12, iPhone and iPad: new-phone mode. The old phone exports photos and videos (originals, with
/// the creation date as the file's date; iCloud-only items are downloaded first or counted as
/// skipped), contacts (one vCard) and calendars (one iCalendar file) in small chunks; a stopped run
/// resumes. The new phone imports each file through PhotoKit, Contacts and EventKit. Messages,
/// call history and app data stay with the official tools, and the report says so.
enum Migrate {
    static let chunk = 30

    struct Counts { var photos = 0, videos = 0, contacts = 0, events = 0 }

    static func requestAccess(write: Bool) async {
        _ = write // reading and writing both need read-write photo access
        _ = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
        _ = try? await CNContactStore().requestAccess(for: .contacts)
        _ = try? await EKEventStore().requestFullAccessToEvents()
    }

    static func inventory() -> Counts {
        var c = Counts()
        c.photos = PHAsset.fetchAssets(with: .image, options: nil).count
        c.videos = PHAsset.fetchAssets(with: .video, options: nil).count
        c.contacts = contacts().count
        c.events = events().count
        return c
    }

    // MARK: old phone

    static func contacts() -> [FfiContact] {
        let keys: [CNKeyDescriptor] = [CNContactGivenNameKey, CNContactFamilyNameKey, CNContactPhoneNumbersKey, CNContactEmailAddressesKey,
                                       CNContactOrganizationNameKey, CNContactBirthdayKey].map { $0 as CNKeyDescriptor }
            + [CNContactFormatter.descriptorForRequiredKeys(for: .fullName)]
        var out: [FfiContact] = []
        let req = CNContactFetchRequest(keysToFetch: keys)
        try? CNContactStore().enumerateContacts(with: req) { c, _ in
            let label = { (l: String?) -> String in
                switch l {
                case CNLabelPhoneNumberMobile, CNLabelPhoneNumberiPhone: "mobile"
                case CNLabelHome: "home"
                case CNLabelWork: "work"
                default: "other"
                }
            }
            var birthday = ""
            if let b = c.birthday, let m = b.month, let d = b.day {
                birthday = b.year.map { String(format: "%04d-%02d-%02d", $0, m, d) } ?? String(format: "--%02d-%02d", m, d)
            }
            out.append(FfiContact(
                given: c.givenName, family: c.familyName, full: CNContactFormatter.string(from: c, style: .fullName) ?? "",
                phones: c.phoneNumbers.map { FfiLabeled(label: label($0.label), value: $0.value.stringValue) },
                emails: c.emailAddresses.map { FfiLabeled(label: label($0.label), value: $0.value as String) },
                org: c.organizationName, note: "", birthday: birthday))
        }
        return out
    }

    static func events() -> [FfiCalEvent] {
        let store = EKEventStore()
        guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else { return [] }
        // EventKit searches at most four years at a time: two years back, two ahead
        let now = Date()
        var out: [FfiCalEvent] = []
        var seen = Set<String>()
        for (from, to) in [(-730.0, 0.0), (0.0, 730.0)] {
            let pred = store.predicateForEvents(withStart: now.addingTimeInterval(from * 86_400), end: now.addingTimeInterval(to * 86_400),
                                                calendars: nil)
            for e in store.events(matching: pred) where seen.insert(e.calendarItemIdentifier).inserted {
                let freq: String = switch e.recurrenceRules?.first?.frequency {
                case .daily: "DAILY"
                case .weekly: "WEEKLY"
                case .monthly: "MONTHLY"
                case .yearly: "YEARLY"
                default: ""
                }
                out.append(FfiCalEvent(
                    uid: e.calendarItemExternalIdentifier ?? e.calendarItemIdentifier, title: e.title ?? "",
                    startMs: ms(e.startDate, allDay: e.isAllDay), endMs: ms(e.endDate.addingTimeInterval(e.isAllDay ? 1 : 0), allDay: e.isAllDay),
                    allDay: e.isAllDay, location: e.location ?? "", notes: e.notes ?? "", repeat: freq, calendar: e.calendar.title))
            }
        }
        return out
    }

    /// All-day dates are kept as midnight UTC of the same calendar day.
    static func ms(_ d: Date, allDay: Bool) -> Int64 {
        guard allDay else { return Int64(d.timeIntervalSince1970 * 1000) }
        var utc = Calendar(identifier: .gregorian)
        utc.timeZone = TimeZone(identifier: "UTC")!
        let parts = Calendar.current.dateComponents([.year, .month, .day], from: d)
        return Int64((utc.date(from: parts) ?? d).timeIntervalSince1970 * 1000)
    }

    /// Writes one asset's original to `dir` (and its name); nil when it can't (iCloud-only and offline).
    static func export(_ asset: PHAsset, to dir: URL) async -> (URL, String)? {
        guard let res = PHAssetResource.assetResources(for: asset).first(where: { [.photo, .video, .fullSizePhoto, .fullSizeVideo].contains($0.type) })
        else { return nil }
        let url = dir.appending(path: "\(UUID().uuidString)-\(res.originalFilename)")
        let opts = PHAssetResourceRequestOptions()
        opts.isNetworkAccessAllowed = true
        do {
            try await PHAssetResourceManager.default().writeData(for: res, toFile: url, options: opts)
            if let date = asset.creationDate {
                try? FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: url.path)
            }
            return (url, res.originalFilename)
        } catch {
            return nil
        }
    }

    static func send(node: FerryNode, peer: FfiPeer, photos: Bool, videos: Bool, contacts doContacts: Bool, calendars: Bool,
                     progress: @escaping @MainActor (Int, Int) -> Void) async -> FfiEvent {
        let dir = FileManager.default.temporaryDirectory.appending(path: "migrate")
        try? FileManager.default.removeItem(at: dir)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        var moved: [String: (UInt64, UInt64)] = [:]
        var unread = 0
        var failed: [String] = []
        func tally(_ cat: String, _ n: Int, _ bytes: UInt64) {
            let m = moved[cat] ?? (0, 0)
            moved[cat] = (m.0 + UInt64(n), m.1 + bytes)
        }
        var assets: [(String, PHAsset)] = []
        for (on, type, cat) in [(photos, PHAssetMediaType.image, "photos"), (videos, PHAssetMediaType.video, "videos")] where on {
            PHAsset.fetchAssets(with: type, options: nil).enumerateObjects { a, _, _ in assets.append((cat, a)) }
        }
        let pending = Set((try? node.migratePending(peerId: peer.id, ids: assets.map { "\($0.0)-\($0.1.localIdentifier)" })) ?? [])
        let todo = assets.filter { pending.contains("\($0.0)-\($0.1.localIdentifier)") }
        let total = todo.count + (doContacts ? 1 : 0) + (calendars ? 1 : 0)
        var done = 0
        await progress(done, total)
        var finished = true
        do {
            for start in stride(from: 0, to: todo.count, by: chunk) {
                var items: [FfiMigrateItem] = []
                for (cat, a) in todo[start..<min(start + chunk, todo.count)] {
                    guard let (url, name) = await export(a, to: dir) else { unread += 1; continue }
                    items.append(FfiMigrateItem(id: "\(cat)-\(a.localIdentifier)", category: cat, path: url.path, name: name))
                }
                let r = try await node.sendMigrate(peerId: peer.id, items: items)
                for i in items where r.arrived.contains(i.id) {
                    let size = ((try? FileManager.default.attributesOfItem(atPath: i.path))?[.size] as? NSNumber)?.uint64Value ?? 0
                    tally(i.category, 1, size)
                }
                failed += r.failed
                items.forEach { try? FileManager.default.removeItem(atPath: $0.path) }
                done += min(chunk, todo.count - start)
                await progress(done, total)
            }
            if doContacts {
                let cs = contacts()
                let url = dir.appending(path: "contacts.vcf")
                let text = migrateWriteVcards(contacts: cs)
                try text.write(to: url, atomically: true, encoding: .utf8)
                let r = try await node.sendMigrate(peerId: peer.id, items: [FfiMigrateItem(id: "contacts-\(digest(text))", category: "contacts",
                                                                                           path: url.path, name: "contacts.vcf")])
                if r.failed.isEmpty { tally("contacts", cs.count, r.bytes) } else { failed += r.failed }
                done += 1
                await progress(done, total)
            }
            if calendars {
                let es = events()
                let url = dir.appending(path: "calendars.ics")
                let text = migrateWriteIcs(events: es)
                try text.write(to: url, atomically: true, encoding: .utf8)
                let r = try await node.sendMigrate(peerId: peer.id, items: [FfiMigrateItem(id: "calendars-\(digest(text))", category: "calendars",
                                                                                           path: url.path, name: "calendars.ics")])
                if r.failed.isEmpty { tally("calendars", es.count, r.bytes) } else { failed += r.failed }
                done += 1
                await progress(done, total)
            }
        } catch {
            finished = false
        }
        var skipped: [FfiMigrateSkipped] = []
        if unread > 0 {
            skipped.append(FfiMigrateSkipped(what: "iCloud-only photos and videos", count: UInt64(unread),
                                             reason: "They couldn't be downloaded to this iPhone", route: "Download them in Photos, then start again"))
        }
        if !failed.isEmpty {
            skipped.append(FfiMigrateSkipped(what: "Items the new phone couldn't place", count: UInt64(failed.count), reason: failed.prefix(3).joined(separator: ", "), route: ""))
        }
        skipped += migrateStandardSkips(from: "ios", to: peer.platform)
        let report = FfiEvent.migrateReport(moved: moved.sorted { $0.key < $1.key }.map { FfiMigrateMoved(category: $0.key, count: $0.value.0, bytes: $0.value.1) },
                                            skipped: skipped, finished: finished)
        try? await node.sendEvent(peerId: peer.id, event: report)
        return report
    }

    /// A stable id for an export's content (changed contacts go again; the same ones don't).
    static func digest(_ s: String) -> String {
        SHA256.hash(data: Data(s.utf8)).prefix(8).map { String(format: "%02x", $0) }.joined()
    }

    // MARK: new phone

    final class Importer: FfiMigrateImporter, @unchecked Sendable {
        let from: String
        init(from: String) { self.from = from }

        func importFile(path: String, category: String, modifiedMs: Int64) -> Bool {
            let url = URL(fileURLWithPath: path)
            let date = Date(timeIntervalSince1970: Double(modifiedMs) / 1000)
            let ok: Bool
            switch category {
            case "photos", "videos":
                ok = (try? PHPhotoLibrary.shared().performChangesAndWait {
                    let req = PHAssetCreationRequest.forAsset()
                    let opts = PHAssetResourceCreationOptions()
                    opts.shouldMoveFile = true
                    opts.originalFilename = url.lastPathComponent
                    req.addResource(with: category == "videos" ? .video : .photo, fileURL: url, options: opts)
                    req.creationDate = date
                }) != nil
            case "contacts":
                ok = importContacts(url)
            case "calendars":
                ok = importEvents(url)
            default:
                return true // files stay in Ferry's folder in the Files app
            }
            if ok { try? FileManager.default.removeItem(at: url) }
            return ok
        }

        private func importContacts(_ url: URL) -> Bool {
            guard let text = try? String(contentsOf: url, encoding: .utf8) else { return false }
            let save = CNSaveRequest()
            for c in migrateReadVcards(text: text) {
                let m = CNMutableContact()
                m.givenName = c.given
                m.familyName = c.family
                if c.given.isEmpty, c.family.isEmpty { m.givenName = c.full }
                m.organizationName = c.org
                let label = { (l: String) -> String in
                    switch l { case "mobile": CNLabelPhoneNumberMobile; case "home": CNLabelHome; case "work": CNLabelWork; default: CNLabelOther }
                }
                m.phoneNumbers = c.phones.map { CNLabeledValue(label: label($0.label), value: CNPhoneNumber(stringValue: $0.value)) }
                m.emailAddresses = c.emails.map { CNLabeledValue(label: label($0.label), value: $0.value as NSString) }
                let parts = c.birthday.split(separator: "-").compactMap { Int($0) }
                if parts.count == 3 {
                    m.birthday = DateComponents(year: parts[0], month: parts[1], day: parts[2])
                } else if parts.count == 2 {
                    m.birthday = DateComponents(month: parts[0], day: parts[1])
                }
                save.add(m, toContainerWithIdentifier: nil)
            }
            return (try? CNContactStore().execute(save)) != nil
        }

        private func importEvents(_ url: URL) -> Bool {
            guard let text = try? String(contentsOf: url, encoding: .utf8) else { return false }
            let store = EKEventStore()
            guard EKEventStore.authorizationStatus(for: .event) == .fullAccess else { return false }
            let cal = EKCalendar(for: .event, eventStore: store)
            cal.title = "From \(from)"
            cal.source = store.defaultCalendarForNewEvents?.source ?? store.sources.first { $0.sourceType == .local }
            guard (try? store.saveCalendar(cal, commit: true)) != nil else { return false }
            var utc = Calendar(identifier: .gregorian)
            utc.timeZone = TimeZone(identifier: "UTC")!
            for e in migrateReadIcs(text: text) {
                let ev = EKEvent(eventStore: store)
                ev.calendar = cal
                ev.title = e.title
                ev.location = e.location.isEmpty ? nil : e.location
                ev.notes = e.notes.isEmpty ? nil : e.notes
                ev.isAllDay = e.allDay
                let start = Date(timeIntervalSince1970: Double(e.startMs) / 1000)
                let end = Date(timeIntervalSince1970: Double(e.endMs) / 1000)
                if e.allDay {
                    // the same calendar day here as it was there
                    let s = utc.dateComponents([.year, .month, .day], from: start)
                    let en = utc.dateComponents([.year, .month, .day], from: end.addingTimeInterval(-1))
                    ev.startDate = Calendar.current.date(from: s) ?? start
                    ev.endDate = Calendar.current.date(from: en) ?? end
                } else {
                    ev.startDate = start
                    ev.endDate = end
                }
                let freq: EKRecurrenceFrequency? = switch e.repeat {
                case "DAILY": .daily
                case "WEEKLY": .weekly
                case "MONTHLY": .monthly
                case "YEARLY": .yearly
                default: nil
                }
                if let freq { ev.recurrenceRules = [EKRecurrenceRule(recurrenceWith: freq, interval: 1, end: nil)] }
                try? store.save(ev, span: .thisEvent, commit: false)
            }
            return (try? store.commit()) != nil
        }
    }
}

/// P12: the new-phone screen (both roles).
struct NewPhoneView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var role = 0 // 0 none, 1 new, 2 old
    @State private var peer: FfiPeer?
    @State private var counts = Migrate.Counts()
    @State private var picks = [true, true, true, true]
    @State private var progress: (Int, Int)?
    @State private var status = ""

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text("Setting up a new phone? Its own tool comes first: Transfer to Android on this iPhone, or Move to iOS on an Android phone. "
                        + "Only they move messages, call history and app data. Afterwards, Ferry moves photos, videos, contacts and calendars, "
                        + "and can pick up where it stopped.")
                        .font(.callout)
                }
                Picker("This is", selection: $role) {
                    Text("Choose").tag(0)
                    Text("The new phone").tag(1)
                    Text("The old phone").tag(2)
                }
                .onChange(of: role) { _, r in
                    Task {
                        await Migrate.requestAccess(write: r == 1)
                        if r == 2 { counts = Migrate.inventory() }
                    }
                }
                if role != 0 {
                    Section(role == 1 ? "Coming from" : "Going to") {
                        ForEach(model.peers.filter { ["android", "ios", "ipados"].contains($0.platform) }, id: \.id) { p in
                            Button {
                                peer = p
                                if role == 1 { model.migrateFrom(p) }
                            } label: {
                                HStack { Text(p.name); Spacer(); if peer?.id == p.id { Image(systemName: "checkmark") } }
                            }
                        }
                    }
                }
                if role == 2, let peer {
                    Section("What to move") {
                        Toggle("Photos (\(counts.photos))", isOn: $picks[0])
                        Toggle("Videos (\(counts.videos))", isOn: $picks[1])
                        Toggle("Contacts (\(counts.contacts))", isOn: $picks[2])
                        Toggle("Calendars (\(counts.events))", isOn: $picks[3])
                        Button("Start moving") { start(peer) }.disabled(progress != nil || !picks.contains(true))
                    }
                }
                if let p = progress {
                    ProgressView(value: p.1 == 0 ? 1 : Double(p.0) / Double(p.1)) { Text("\(p.0) of \(p.1)") }
                }
                if !status.isEmpty { Text(status) }
                if role == 1, let r = model.migrateReport { Text(Self.summary(r)) }
            }
            .navigationTitle("Moving to a new phone")
            .toolbar { Button("Close") { model.migrateFrom(nil); dismiss() } }
        }
    }

    private func start(_ to: FfiPeer) {
        guard let node = model.node else { return }
        let p = picks
        Task {
            let r = await Migrate.send(node: node, peer: to, photos: p[0], videos: p[1], contacts: p[2], calendars: p[3]) { d, t in progress = (d, t) }
            progress = nil
            status = Self.summary(r)
        }
    }

    static func summary(_ e: FfiEvent) -> String {
        guard case let .migrateReport(moved, skipped, finished) = e else { return "" }
        var lines = [finished ? "Done." : "Stopped before the end. Start again to pick up where it was."]
        lines += moved.map { "\($0.count) \($0.category) moved" }
        lines += skipped.map { s in
            "\(s.what): \(s.reason)" + (s.count > 0 ? " (\(s.count))" : "") + (s.route.isEmpty ? "" : ". \(s.route)")
        }
        return lines.joined(separator: "\n")
    }
}
