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
        DriveClient.shared.stat(path: path(for: identifier)) { entry, error in
            if let error {
                completionHandler(nil, error)
                return
            }
            completionHandler(TesseraItem(entry: entry, identifier: identifier), nil)
        }
        return Progress()
    }

    func fetchContents(for itemIdentifier: NSFileProviderItemIdentifier, version requestedVersion: NSFileProviderItemVersion?, request: NSFileProviderRequest, completionHandler: @escaping (URL?, NSFileProviderItem?, Error?) -> Void) -> Progress {
        let itemPath = path(for: itemIdentifier)
        DriveClient.shared.read(path: itemPath) { data, error in
            if let error {
                completionHandler(nil, nil, error)
                return
            }
            let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            do {
                try data.write(to: url)
                completionHandler(url, TesseraItem(entry: DriveEntry(path: itemPath, name: (itemPath as NSString).lastPathComponent, dir: false, size: Int64(data.count)), identifier: itemIdentifier), nil)
            } catch {
                completionHandler(nil, nil, error)
            }
        }
        return Progress()
    }

    func createItem(basedOn itemTemplate: NSFileProviderItem, fields: NSFileProviderItemFields, contents url: URL?, options: NSFileProviderCreateItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void) -> Progress {
        let parent = path(for: itemTemplate.parentItemIdentifier)
        let name = itemTemplate.filename
        let itemPath = parent.isEmpty ? name : "\(parent)/\(name)"
        if itemTemplate.contentType == .folder {
            DriveClient.shared.mkdir(path: itemPath) { error in
                if let error {
                    completionHandler(nil, [], false, error)
                    return
                }
                completionHandler(TesseraItem(entry: DriveEntry(path: itemPath, name: name, dir: true, size: 0), identifier: NSFileProviderItemIdentifier(itemPath)), [], false, nil)
            }
        } else {
            let data = (try? Data(contentsOf: url ?? URL(fileURLWithPath: "/dev/null"))) ?? Data()
            DriveClient.shared.write(path: itemPath, data: data) { error in
                if let error {
                    completionHandler(nil, [], false, error)
                    return
                }
                completionHandler(TesseraItem(entry: DriveEntry(path: itemPath, name: name, dir: false, size: Int64(data.count)), identifier: NSFileProviderItemIdentifier(itemPath)), [], false, nil)
            }
        }
        return Progress()
    }

    func modifyItem(_ item: NSFileProviderItem, baseVersion version: NSFileProviderItemVersion, changedFields: NSFileProviderItemFields, contents newContents: URL?, options: NSFileProviderModifyItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void) -> Progress {
        let current = path(for: item.itemIdentifier)
        var dest = current
        if changedFields.contains(.filename) || changedFields.contains(.parentItemIdentifier) {
            let parent = path(for: item.parentItemIdentifier)
            dest = parent.isEmpty ? item.filename : "\(parent)/\(item.filename)"
        }
        let finish: (Error?) -> Void = { error in
            if let error {
                completionHandler(nil, [], false, error)
                return
            }
            completionHandler(TesseraItem(entry: DriveEntry(path: dest, name: item.filename, dir: item.contentType == .folder, size: 0), identifier: NSFileProviderItemIdentifier(dest)), [], false, nil)
        }
        if dest != current {
            DriveClient.shared.rename(path: current, dest: dest) { error in
                if let error {
                    finish(error)
                    return
                }
                if let newContents, let data = try? Data(contentsOf: newContents) {
                    DriveClient.shared.write(path: dest, data: data, done: finish)
                } else {
                    finish(nil)
                }
            }
        } else if let newContents, let data = try? Data(contentsOf: newContents) {
            DriveClient.shared.write(path: current, data: data, done: finish)
        } else {
            finish(nil)
        }
        return Progress()
    }

    func deleteItem(identifier: NSFileProviderItemIdentifier, baseVersion version: NSFileProviderItemVersion, options: NSFileProviderDeleteItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (Error?) -> Void) -> Progress {
        DriveClient.shared.remove(path: path(for: identifier), done: completionHandler)
        return Progress()
    }

    func enumerator(for containerItemIdentifier: NSFileProviderItemIdentifier, request: NSFileProviderRequest) throws -> NSFileProviderEnumerator {
        TesseraEnumerator(path: path(for: containerItemIdentifier))
    }

    private func path(for identifier: NSFileProviderItemIdentifier) -> String {
        identifier == .rootContainer ? "" : identifier.rawValue
    }
}

struct DriveEntry {
    var path: String
    var name: String
    var dir: Bool
    var size: Int64
}

final class TesseraItem: NSObject, NSFileProviderItem {
    let itemIdentifier: NSFileProviderItemIdentifier
    private let entry: DriveEntry

    init(entry: DriveEntry, identifier: NSFileProviderItemIdentifier) {
        self.entry = entry
        self.itemIdentifier = identifier == .rootContainer ? .rootContainer : NSFileProviderItemIdentifier(entry.path.isEmpty ? identifier.rawValue : entry.path)
    }

    init(identifier: NSFileProviderItemIdentifier) {
        let raw = identifier == .rootContainer ? "" : identifier.rawValue
        self.entry = DriveEntry(path: raw, name: identifier == .rootContainer ? "Tessera" : (raw as NSString).lastPathComponent, dir: false, size: 0)
        self.itemIdentifier = identifier
    }

    var parentItemIdentifier: NSFileProviderItemIdentifier {
        if itemIdentifier == .rootContainer || entry.path.isEmpty {
            return .rootContainer
        }
        let parent = (entry.path as NSString).deletingLastPathComponent
        if parent.isEmpty || parent == "." || parent == "/" {
            return .rootContainer
        }
        return NSFileProviderItemIdentifier(parent)
    }

    var capabilities: NSFileProviderItemCapabilities { [.allowsReading, .allowsWriting, .allowsRenaming, .allowsReparenting, .allowsTrashing, .allowsDeleting] }
    var filename: String {
        itemIdentifier == .rootContainer ? "Tessera" : entry.name
    }
    var contentType: UTType { entry.dir || itemIdentifier == .rootContainer ? .folder : .data }
}

final class TesseraEnumerator: NSObject, NSFileProviderEnumerator {
    let path: String
    init(path: String) { self.path = path }
    func invalidate() {}
    func enumerateItems(for observer: NSFileProviderEnumerationObserver, startingAt page: NSFileProviderPage) {
        DriveClient.shared.readdir(path: path) { entries, error in
            if let error {
                observer.finishEnumeratingWithError(error)
                return
            }
            observer.didEnumerate(entries.map { TesseraItem(entry: $0, identifier: NSFileProviderItemIdentifier($0.path)) })
            observer.finishEnumerating(upTo: nil)
        }
    }
    func enumerateChanges(for observer: NSFileProviderChangeObserver, from anchor: NSFileProviderSyncAnchor) {
        observer.finishEnumeratingChanges(upTo: anchor, moreComing: false)
    }
    func currentSyncAnchor(completionHandler: @escaping (NSFileProviderSyncAnchor?) -> Void) {
        completionHandler(NSFileProviderSyncAnchor(Data("tessera".utf8)))
    }
}

final class DriveClient {
    static let shared = DriveClient()
    private var socketPath: String {
        if let group = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: "group.storage.tessera.desktop") {
            return group.appendingPathComponent("drive.sock").path
        }
        let home = FileManager.default.homeDirectoryForCurrentUser
        return home.appendingPathComponent("Library/Group Containers/group.storage.tessera.desktop/drive.sock").path
    }

    func readdir(path: String, done: @escaping ([DriveEntry], Error?) -> Void) {
        send(["op": "readdir", "path": path]) { reply, error in
            if let error {
                done([], error)
                return
            }
            let rows = (reply["entries"] as? [[String: Any]]) ?? []
            let entries = rows.compactMap { row -> DriveEntry? in
                guard let path = row["path"] as? String else { return nil }
                return DriveEntry(
                    path: path,
                    name: (row["name"] as? String) ?? (path as NSString).lastPathComponent,
                    dir: (row["dir"] as? Bool) ?? false,
                    size: (row["size"] as? NSNumber)?.int64Value ?? 0
                )
            }
            done(entries, nil)
        }
    }

    func stat(path: String, done: @escaping (DriveEntry, Error?) -> Void) {
        if path.isEmpty {
            done(DriveEntry(path: "", name: "Tessera", dir: true, size: 0), nil)
            return
        }
        let parent = (path as NSString).deletingLastPathComponent
        let folder = (parent == "." || parent == "/") ? "" : parent
        readdir(path: folder) { entries, error in
            if let found = entries.first(where: { $0.path == path }) {
                done(found, nil)
            } else {
                done(DriveEntry(path: path, name: (path as NSString).lastPathComponent, dir: false, size: 0), error)
            }
        }
    }

    func read(path: String, done: @escaping (Data, Error?) -> Void) {
        send(["op": "read", "path": path]) { reply, error in
            if let error {
                done(Data(), error)
                return
            }
            if let b64 = reply["data_b64"] as? String, let data = Data(base64Encoded: b64) {
                done(data, nil)
            } else {
                done(Data(), NSError(domain: "Tessera", code: 2, userInfo: [NSLocalizedDescriptionKey: "The file couldn't be opened."]))
            }
        }
    }

    func write(path: String, data: Data, done: @escaping (Error?) -> Void) {
        send(["op": "write", "path": path, "data_b64": data.base64EncodedString()]) { reply, error in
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

    private static func replyError(_ reply: [String: Any]) -> Error? {
        if (reply["ok"] as? Bool) == true {
            return nil
        }
        return NSError(domain: "Tessera", code: 1, userInfo: [NSLocalizedDescriptionKey: "Tessera Drive couldn't finish that change."])
    }

    private func send(_ payload: [String: String], done: @escaping ([String: Any], Error?) -> Void) {
        DispatchQueue.global().async {
            guard let body = try? JSONSerialization.data(withJSONObject: payload) else {
                done([:], NSError(domain: "Tessera", code: 3))
                return
            }
            let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            if fd < 0 {
                done([:], NSError(domain: "Tessera", code: 4))
                return
            }
            var addr = sockaddr_un()
            addr.sun_family = sa_family_t(AF_UNIX)
            let path = self.socketPath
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
                done([:], NSError(domain: "NSPOSIXErrorDomain", code: Int(errno)))
                return
            }
            var header = UInt32(body.count).bigEndian
            let wroteHeader = withUnsafeBytes(of: &header) { Darwin.write(fd, $0.baseAddress, 4) }
            let wroteBody = body.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, body.count) }
            if wroteHeader != 4 || wroteBody != body.count {
                Darwin.close(fd)
                done([:], NSError(domain: "Tessera", code: 5))
                return
            }
            var lenBuf = [UInt8](repeating: 0, count: 4)
            if !Self.readFully(fd, into: &lenBuf) {
                Darwin.close(fd)
                done([:], NSError(domain: "Tessera", code: 6))
                return
            }
            let length = Int(UInt32(lenBuf[0]) << 24 | UInt32(lenBuf[1]) << 16 | UInt32(lenBuf[2]) << 8 | UInt32(lenBuf[3]))
            var payload = [UInt8](repeating: 0, count: max(length, 0))
            if length > 0 && !Self.readFully(fd, into: &payload) {
                Darwin.close(fd)
                done([:], NSError(domain: "Tessera", code: 7))
                return
            }
            Darwin.close(fd)
            if let reply = try? JSONSerialization.jsonObject(with: Data(payload)) as? [String: Any] {
                done(reply, nil)
            } else {
                done([:], NSError(domain: "Tessera", code: 8))
            }
        }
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
