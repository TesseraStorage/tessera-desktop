import Darwin
import FileProvider
import Foundation
import UniformTypeIdentifiers

/// Native Finder integration. The extension asks the running Tessera app
/// for directory listings and file bytes. Unsigned development builds still
/// compile; the desktop window explains when approval is needed.
final class FileProviderExtension: NSObject, NSFileProviderReplicatedExtension {
    private let domain: NSFileProviderDomain

    required init(domain: NSFileProviderDomain) {
        self.domain = domain
        super.init()
    }

    func invalidate() {}

    func item(for identifier: NSFileProviderItemIdentifier, request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, Error?) -> Void) -> Progress {
        DriveClient.shared.stat(identifier: identifier) { entry, error in
            if let error {
                completionHandler(nil, error)
                return
            }
            guard let entry else {
                completionHandler(nil, NSFileProviderError(.noSuchItem))
                return
            }
            completionHandler(TesseraItem(entry: entry), nil)
        }
        return Progress()
    }

    func fetchContents(for itemIdentifier: NSFileProviderItemIdentifier, version requestedVersion: NSFileProviderItemVersion?, request: NSFileProviderRequest, completionHandler: @escaping (URL?, NSFileProviderItem?, Error?) -> Void) -> Progress {
        DriveClient.shared.stat(identifier: itemIdentifier) { entry, error in
            if let error {
                completionHandler(nil, nil, error)
                return
            }
            guard let entry else {
                completionHandler(nil, nil, NSFileProviderError(.noSuchItem))
                return
            }
            DriveClient.shared.read(entry: entry) { url, error in
                if let error {
                    completionHandler(nil, nil, error)
                    return
                }
                guard let url else {
                    completionHandler(nil, nil, NSFileProviderError(.cannotSynchronize))
                    return
                }
                completionHandler(url, TesseraItem(entry: entry), nil)
            }
        }
        return Progress()
    }

    func createItem(basedOn itemTemplate: NSFileProviderItem, fields: NSFileProviderItemFields, contents url: URL?, options: NSFileProviderCreateItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void) -> Progress {
        DriveClient.shared.path(for: itemTemplate.parentItemIdentifier) { parent, error in
            if let error {
                completionHandler(nil, [], false, error)
                return
            }
            let name = itemTemplate.filename
            let itemPath = parent.isEmpty ? name : "\(parent)/\(name)"
            if itemTemplate.contentType == .folder {
                DriveClient.shared.mkdir(path: itemPath) { error in
                    if let error {
                        completionHandler(nil, [], false, error)
                        return
                    }
                    DriveClient.shared.stat(path: itemPath) { entry, error in
                        if let error {
                            completionHandler(nil, [], false, error)
                            return
                        }
                        completionHandler(entry.map(TesseraItem.init(entry:)), [], false, nil)
                    }
                }
            } else {
                guard let url else {
                    completionHandler(nil, [], false, NSFileProviderError(.cannotSynchronize))
                    return
                }
                DriveClient.shared.write(path: itemPath, from: url) { error in
                    if let error {
                        completionHandler(nil, [], false, error)
                        return
                    }
                    DriveClient.shared.stat(path: itemPath) { entry, error in
                        if let error {
                            completionHandler(nil, [], false, error)
                            return
                        }
                        completionHandler(entry.map(TesseraItem.init(entry:)), [], false, nil)
                    }
                }
            }
        }
        return Progress()
    }

    func modifyItem(_ item: NSFileProviderItem, baseVersion version: NSFileProviderItemVersion, changedFields: NSFileProviderItemFields, contents newContents: URL?, options: NSFileProviderModifyItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void) -> Progress {
        DriveClient.shared.path(for: item.itemIdentifier) { current, error in
            if let error {
                completionHandler(nil, [], false, error)
                return
            }
            DriveClient.shared.path(for: item.parentItemIdentifier) { parent, error in
                if let error {
                    completionHandler(nil, [], false, error)
                    return
                }
                var dest = current
                if changedFields.contains(.filename) || changedFields.contains(.parentItemIdentifier) {
                    dest = parent.isEmpty ? item.filename : "\(parent)/\(item.filename)"
                }
                let finish: (Error?) -> Void = { error in
                    if let error {
                        completionHandler(nil, [], false, error)
                        return
                    }
                    DriveClient.shared.stat(path: dest) { entry, error in
                        if let error {
                            completionHandler(nil, [], false, error)
                            return
                        }
                        completionHandler(entry.map(TesseraItem.init(entry:)), [], false, nil)
                    }
                }
                if dest != current {
                    DriveClient.shared.rename(path: current, dest: dest) { error in
                        if let error {
                            finish(error)
                            return
                        }
                        if let newContents {
                            DriveClient.shared.write(path: dest, from: newContents, done: finish)
                        } else {
                            finish(nil)
                        }
                    }
                } else if let newContents {
                    DriveClient.shared.write(path: current, from: newContents, done: finish)
                } else {
                    finish(nil)
                }
            }
        }
        return Progress()
    }

    func deleteItem(identifier: NSFileProviderItemIdentifier, baseVersion version: NSFileProviderItemVersion, options: NSFileProviderDeleteItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (Error?) -> Void) -> Progress {
        DriveClient.shared.path(for: identifier) { path, error in
            if let error {
                completionHandler(error)
                return
            }
            DriveClient.shared.remove(path: path, done: completionHandler)
        }
        return Progress()
    }

    func enumerator(for containerItemIdentifier: NSFileProviderItemIdentifier, request: NSFileProviderRequest) throws -> NSFileProviderEnumerator {
        TesseraEnumerator(identifier: containerItemIdentifier)
    }
}

struct DriveEntry {
    var id: String
    var path: String
    var name: String
    var dir: Bool
    var size: Int64
}

final class TesseraItem: NSObject, NSFileProviderItem {
    let itemIdentifier: NSFileProviderItemIdentifier
    private let entry: DriveEntry

    init(entry: DriveEntry) {
        self.entry = entry
        if entry.path.isEmpty {
            self.itemIdentifier = .rootContainer
        } else {
            self.itemIdentifier = NSFileProviderItemIdentifier(entry.id.isEmpty ? entry.path : entry.id)
        }
    }

    var parentItemIdentifier: NSFileProviderItemIdentifier {
        if itemIdentifier == .rootContainer || entry.path.isEmpty {
            return .rootContainer
        }
        let parent = (entry.path as NSString).deletingLastPathComponent
        if parent.isEmpty || parent == "." || parent == "/" {
            return .rootContainer
        }
        return NSFileProviderItemIdentifier("dir:\(parent)")
    }

    var capabilities: NSFileProviderItemCapabilities { [.allowsReading, .allowsWriting, .allowsRenaming, .allowsReparenting, .allowsTrashing, .allowsDeleting] }
    var filename: String {
        itemIdentifier == .rootContainer ? "Tessera" : entry.name
    }
    var contentType: UTType { entry.dir || itemIdentifier == .rootContainer ? .folder : .data }
    var documentSize: NSNumber? { entry.dir ? nil : NSNumber(value: entry.size) }
}

final class TesseraEnumerator: NSObject, NSFileProviderEnumerator {
    let identifier: NSFileProviderItemIdentifier
    init(identifier: NSFileProviderItemIdentifier) { self.identifier = identifier }
    func invalidate() {}
    func enumerateItems(for observer: NSFileProviderEnumerationObserver, startingAt page: NSFileProviderPage) {
        DriveClient.shared.path(for: identifier) { path, error in
            if let error {
                observer.finishEnumeratingWithError(error)
                return
            }
            DriveClient.shared.readdir(path: path) { entries, error in
                if let error {
                    observer.finishEnumeratingWithError(error)
                    return
                }
                observer.didEnumerate(entries.map { TesseraItem(entry: $0) })
                observer.finishEnumerating(upTo: nil)
            }
        }
    }
    func enumerateChanges(for observer: NSFileProviderChangeObserver, from anchor: NSFileProviderSyncAnchor) {
        let cursor = UInt64(String(data: anchor.rawValue, encoding: .utf8)?.dropFirst() ?? "0") ?? 0
        DriveClient.shared.changes(cursor: cursor) { entries, deleted, next, error in
            if let error {
                observer.finishEnumeratingWithError(error)
                return
            }
            if !entries.isEmpty {
                observer.didUpdate(entries.map { TesseraItem(entry: $0) })
            }
            if !deleted.isEmpty {
                observer.didDeleteItems(withIdentifiers: deleted.map { NSFileProviderItemIdentifier($0) })
            }
            let nextAnchor = NSFileProviderSyncAnchor(Data("c\(next)".utf8))
            observer.finishEnumeratingChanges(upTo: nextAnchor, moreComing: false)
        }
    }
    func currentSyncAnchor(completionHandler: @escaping (NSFileProviderSyncAnchor?) -> Void) {
        DriveClient.shared.cursor { cursor, _ in
            completionHandler(NSFileProviderSyncAnchor(Data("c\(cursor)".utf8)))
        }
    }
}

final class DriveClient {
    static let shared = DriveClient()
    private var socketPath: String {
        if let group = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: "group.storage.tessera.desktop") {
            return group.appendingPathComponent("d.sock").path
        }
        let home = FileManager.default.homeDirectoryForCurrentUser
        return home.appendingPathComponent("Library/Group Containers/group.storage.tessera.desktop/d.sock").path
    }

    private var containerURL: URL {
        if let group = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: "group.storage.tessera.desktop") {
            return group
        }
        return FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Group Containers/group.storage.tessera.desktop")
    }

    func path(for identifier: NSFileProviderItemIdentifier, done: @escaping (String, Error?) -> Void) {
        if identifier == .rootContainer {
            done("", nil)
            return
        }
        let raw = identifier.rawValue
        if raw.hasPrefix("dir:") {
            done(String(raw.dropFirst(4)), nil)
            return
        }
        if raw.hasPrefix("path:") {
            done(String(raw.dropFirst(5)), nil)
            return
        }
        send(["op": "stat", "id": raw]) { reply, error in
            if let error {
                done("", error)
                return
            }
            if let entry = Self.entry(from: reply["entry"] as? [String: Any]) {
                done(entry.path, nil)
            } else {
                done("", NSFileProviderError(.noSuchItem))
            }
        }
    }

    func readdir(path: String, done: @escaping ([DriveEntry], Error?) -> Void) {
        send(["op": "readdir", "path": path]) { reply, error in
            if let error {
                done([], error)
                return
            }
            let rows = (reply["entries"] as? [[String: Any]]) ?? []
            done(rows.compactMap(Self.entry(from:)), nil)
        }
    }

    func stat(identifier: NSFileProviderItemIdentifier, done: @escaping (DriveEntry?, Error?) -> Void) {
        path(for: identifier) { path, error in
            if let error {
                done(nil, error)
                return
            }
            self.stat(path: path, done: done)
        }
    }

    func stat(path: String, done: @escaping (DriveEntry?, Error?) -> Void) {
        if path.isEmpty {
            done(DriveEntry(id: "", path: "", name: "Tessera", dir: true, size: 0), nil)
            return
        }
        send(["op": "stat", "path": path]) { reply, error in
            if let error {
                done(nil, error)
                return
            }
            done(Self.entry(from: reply["entry"] as? [String: Any]), nil)
        }
    }

    func read(entry: DriveEntry, done: @escaping (URL?, Error?) -> Void) {
        let dest = containerURL.appendingPathComponent("tmp-\(UUID().uuidString)")
        send(["op": "read", "path": entry.path, "file": dest.path]) { reply, error in
            if let error {
                try? FileManager.default.removeItem(at: dest)
                done(nil, error)
                return
            }
            let file = (reply["file"] as? String) ?? dest.path
            if !FileManager.default.fileExists(atPath: file) {
                done(nil, NSFileProviderError(.cannotSynchronize))
                return
            }
            done(URL(fileURLWithPath: file), nil)
        }
    }

    func write(path: String, from url: URL, done: @escaping (Error?) -> Void) {
        let dest = containerURL.appendingPathComponent("tmp-\(UUID().uuidString)")
        do {
            if FileManager.default.fileExists(atPath: dest.path) {
                try FileManager.default.removeItem(at: dest)
            }
            try FileManager.default.copyItem(at: url, to: dest)
        } catch {
            done(Self.mapError(error.localizedDescription))
            return
        }
        send(["op": "write", "path": path, "file": dest.path]) { reply, error in
            try? FileManager.default.removeItem(at: dest)
            done(error ?? Self.replyError(reply))
        }
    }

    func mkdir(path: String, done: @escaping (Error?) -> Void) {
        send(["op": "mkdir", "path": path]) { reply, error in
            done(error ?? Self.replyError(reply))
        }
    }

    func remove(path: String, done: @escaping (Error?) -> Void) {
        send(["op": "remove", "path": path]) { reply, error in
            done(error ?? Self.replyError(reply))
        }
    }

    func rename(path: String, dest: String, done: @escaping (Error?) -> Void) {
        send(["op": "rename", "path": path, "dest": dest]) { reply, error in
            done(error ?? Self.replyError(reply))
        }
    }

    func changes(cursor: UInt64, done: @escaping ([DriveEntry], [String], UInt64, Error?) -> Void) {
        send(["op": "changes", "cursor": String(cursor)]) { reply, error in
            if let error {
                done([], [], cursor, error)
                return
            }
            let rows = (reply["entries"] as? [[String: Any]]) ?? []
            let deleted = (reply["deleted"] as? [String]) ?? []
            let next = (reply["cursor"] as? NSNumber)?.uint64Value ?? cursor
            done(rows.compactMap(Self.entry(from:)), deleted, next, nil)
        }
    }

    func cursor(done: @escaping (UInt64, Error?) -> Void) {
        send(["op": "cursor"]) { reply, error in
            if let error {
                done(0, error)
                return
            }
            done((reply["cursor"] as? NSNumber)?.uint64Value ?? 0, nil)
        }
    }

    private static func entry(from row: [String: Any]?) -> DriveEntry? {
        guard let row, let path = row["path"] as? String else { return nil }
        return DriveEntry(
            id: (row["id"] as? String) ?? path,
            path: path,
            name: (row["name"] as? String) ?? (path as NSString).lastPathComponent,
            dir: (row["dir"] as? Bool) ?? false,
            size: (row["size"] as? NSNumber)?.int64Value ?? 0
        )
    }

    private static func replyError(_ reply: [String: Any]) -> Error? {
        if (reply["ok"] as? Bool) == true {
            return nil
        }
        let detail = (reply["error"] as? String) ?? "Tessera Drive couldn't finish that change."
        return mapError(detail)
    }

    static func mapError(_ detail: String) -> Error {
        let lower = detail.lowercased()
        if lower.contains("sync anchor expired") {
            return NSFileProviderError(.syncAnchorExpired)
        }
        if lower.contains("no such file") || lower.contains("not found") {
            return NSFileProviderError(.noSuchItem)
        }
        if lower.contains("sign in") || lower.contains("not authenticated") || lower.contains("unauthorized") {
            return NSFileProviderError(.notAuthenticated)
        }
        if lower.contains("unreachable") || lower.contains("timed out") || lower.contains("connection") {
            return NSFileProviderError(.serverUnreachable)
        }
        return NSError(domain: NSFileProviderErrorDomain, code: NSFileProviderError.cannotSynchronize.rawValue, userInfo: [NSLocalizedDescriptionKey: detail])
    }

    private func send(_ payload: [String: String], done: @escaping ([String: Any], Error?) -> Void) {
        DispatchQueue.global().async {
            guard let body = try? JSONSerialization.data(withJSONObject: payload) else {
                done([:], NSFileProviderError(.cannotSynchronize))
                return
            }
            let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            if fd < 0 {
                done([:], NSFileProviderError(.serverUnreachable))
                return
            }
            var addr = sockaddr_un()
            addr.sun_family = sa_family_t(AF_UNIX)
            let path = self.socketPath
            if path.utf8.count > 103 {
                Darwin.close(fd)
                done([:], NSFileProviderError(.cannotSynchronize))
                return
            }
            path.withCString { src in
                withUnsafeMutablePointer(to: &addr.sun_path) { dest in
                    dest.withMemoryRebound(to: CChar.self, capacity: 104) { buf in
                        strncpy(buf, src, 103)
                    }
                }
            }
            let connected = withUnsafePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockPtr in
                    Darwin.connect(fd, sockPtr, socklen_t(MemoryLayout<sockaddr_un>.size))
                }
            }
            if connected != 0 {
                Darwin.close(fd)
                done([:], NSFileProviderError(.serverUnreachable))
                return
            }
            var header = UInt32(body.count).bigEndian
            if !Self.writeFully(fd, bytes: withUnsafeBytes(of: &header) { Array($0) }) {
                Darwin.close(fd)
                done([:], NSFileProviderError(.cannotSynchronize))
                return
            }
            let wroteBody = body.withUnsafeBytes { ptr -> Bool in
                Self.writeFully(fd, pointer: ptr.baseAddress, count: body.count)
            }
            if !wroteBody {
                Darwin.close(fd)
                done([:], NSFileProviderError(.cannotSynchronize))
                return
            }
            var lenBuf = [UInt8](repeating: 0, count: 4)
            if !Self.readFully(fd, into: &lenBuf) {
                Darwin.close(fd)
                done([:], NSFileProviderError(.cannotSynchronize))
                return
            }
            let length = Int(UInt32(lenBuf[0]) << 24 | UInt32(lenBuf[1]) << 16 | UInt32(lenBuf[2]) << 8 | UInt32(lenBuf[3]))
            var payload = [UInt8](repeating: 0, count: max(length, 0))
            if length > 0 && !Self.readFully(fd, into: &payload) {
                Darwin.close(fd)
                done([:], NSFileProviderError(.cannotSynchronize))
                return
            }
            Darwin.close(fd)
            if let reply = try? JSONSerialization.jsonObject(with: Data(payload)) as? [String: Any] {
                if (reply["ok"] as? Bool) != true {
                    done(reply, Self.replyError(reply))
                    return
                }
                done(reply, nil)
            } else {
                done([:], NSFileProviderError(.cannotSynchronize))
            }
        }
    }

    private static func writeFully(_ fd: Int32, bytes: [UInt8]) -> Bool {
        bytes.withUnsafeBytes { ptr in
            writeFully(fd, pointer: ptr.baseAddress, count: bytes.count)
        }
    }

    private static func writeFully(_ fd: Int32, pointer: UnsafeRawPointer?, count: Int) -> Bool {
        guard let pointer else { return count == 0 }
        var offset = 0
        while offset < count {
            let n = Darwin.write(fd, pointer.advanced(by: offset), count - offset)
            if n <= 0 {
                return false
            }
            offset += n
        }
        return true
    }

    private static func readFully(_ fd: Int32, into buffer: inout [UInt8]) -> Bool {
        var offset = 0
        let count = buffer.count
        while offset < count {
            let n = buffer.withUnsafeMutableBytes { ptr in
                Darwin.read(fd, ptr.baseAddress!.advanced(by: offset), count - offset)
            }
            if n <= 0 {
                return false
            }
            offset += n
        }
        return true
    }
}
