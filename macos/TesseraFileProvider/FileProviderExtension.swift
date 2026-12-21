import Darwin
import FileProvider
import Foundation
import UniformTypeIdentifiers

/// Native Finder integration. The extension asks the running Tessera app
/// for directory listings and file bytes. Unsigned development builds still
/// compile; the desktop window explains when Finder approval is needed.
final class FileProviderExtension: NSObject, NSFileProviderReplicatedExtension {
    private let domain: NSFileProviderDomain

    required init(domain: NSFileProviderDomain) {
        self.domain = domain
        super.init()
    }

    func invalidate() {}

    func item(for identifier: NSFileProviderItemIdentifier, request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, Error?) -> Void) -> Progress {
        let item = TesseraItem(identifier: identifier)
        completionHandler(item, nil)
        return Progress()
    }

    func fetchContents(for itemIdentifier: NSFileProviderItemIdentifier, version requestedVersion: NSFileProviderItemVersion?, request: NSFileProviderRequest, completionHandler: @escaping (URL?, NSFileProviderItem?, Error?) -> Void) -> Progress {
        let path = itemIdentifier.rawValue == NSFileProviderItemIdentifier.rootContainer.rawValue ? "" : itemIdentifier.rawValue
        DriveClient.shared.read(path: path) { data in
            let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            do {
                try data.write(to: url)
                completionHandler(url, TesseraItem(identifier: itemIdentifier), nil)
            } catch {
                completionHandler(nil, nil, error)
            }
        }
        return Progress()
    }

    func createItem(basedOn itemTemplate: NSFileProviderItem, fields: NSFileProviderItemFields, contents url: URL?, options: NSFileProviderCreateItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void) -> Progress {
        let name = itemTemplate.filename
        if itemTemplate.contentType == .folder {
            DriveClient.shared.mkdir(path: name) {
                completionHandler(TesseraItem(identifier: NSFileProviderItemIdentifier(name)), [], false, nil)
            }
        } else {
            let data = (try? Data(contentsOf: url ?? URL(fileURLWithPath: "/dev/null"))) ?? Data()
            DriveClient.shared.write(path: name, data: data) {
                completionHandler(TesseraItem(identifier: NSFileProviderItemIdentifier(name)), [], false, nil)
            }
        }
        return Progress()
    }

    func modifyItem(_ item: NSFileProviderItem, baseVersion version: NSFileProviderItemVersion, changedFields: NSFileProviderItemFields, contents newContents: URL?, options: NSFileProviderModifyItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void) -> Progress {
        if let newContents, let data = try? Data(contentsOf: newContents) {
            DriveClient.shared.write(path: item.itemIdentifier.rawValue, data: data) {
                completionHandler(item, [], false, nil)
            }
        } else {
            completionHandler(item, [], false, nil)
        }
        return Progress()
    }

    func deleteItem(identifier: NSFileProviderItemIdentifier, baseVersion version: NSFileProviderItemVersion, options: NSFileProviderDeleteItemOptions = [], request: NSFileProviderRequest, completionHandler: @escaping (Error?) -> Void) -> Progress {
        DriveClient.shared.remove(path: identifier.rawValue) {
            completionHandler(nil)
        }
        return Progress()
    }

    func enumerator(for containerItemIdentifier: NSFileProviderItemIdentifier, request: NSFileProviderRequest) throws -> NSFileProviderEnumerator {
        TesseraEnumerator(path: containerItemIdentifier == .rootContainer ? "" : containerItemIdentifier.rawValue)
    }
}

final class TesseraItem: NSObject, NSFileProviderItem {
    let itemIdentifier: NSFileProviderItemIdentifier
    init(identifier: NSFileProviderItemIdentifier) {
        self.itemIdentifier = identifier
    }
    var parentItemIdentifier: NSFileProviderItemIdentifier { .rootContainer }
    var capabilities: NSFileProviderItemCapabilities { [.allowsReading, .allowsWriting, .allowsRenaming, .allowsReparenting, .allowsTrashing, .allowsDeleting] }
    var filename: String {
        itemIdentifier == .rootContainer ? "Tessera" : (itemIdentifier.rawValue as NSString).lastPathComponent
    }
    var contentType: UTType { .data }
}

final class TesseraEnumerator: NSObject, NSFileProviderEnumerator {
    let path: String
    init(path: String) { self.path = path }
    func invalidate() {}
    func enumerateItems(for observer: NSFileProviderEnumerationObserver, startingAt page: NSFileProviderPage) {
        DriveClient.shared.readdir(path: path) { names in
            observer.didEnumerate(names.map { TesseraItem(identifier: NSFileProviderItemIdentifier($0)) })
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
        let home = FileManager.default.homeDirectoryForCurrentUser
        return home.appendingPathComponent("Library/Application Support/Tessera/drive.sock").path
    }

    func readdir(path: String, done: @escaping ([String]) -> Void) {
        send(["op": "readdir", "path": path]) { reply in
            let entries = (reply["entries"] as? [[String: Any]]) ?? []
            done(entries.compactMap { $0["path"] as? String })
        }
    }

    func read(path: String, done: @escaping (Data) -> Void) {
        send(["op": "read", "path": path]) { reply in
            if let b64 = reply["data_b64"] as? String, let data = Data(base64Encoded: b64) {
                done(data)
            } else {
                done(Data())
            }
        }
    }

    func write(path: String, data: Data, done: @escaping () -> Void) {
        send(["op": "write", "path": path, "data_b64": data.base64EncodedString()]) { _ in done() }
    }

    func mkdir(path: String, done: @escaping () -> Void) {
        send(["op": "mkdir", "path": path]) { _ in done() }
    }

    func remove(path: String, done: @escaping () -> Void) {
        send(["op": "remove", "path": path]) { _ in done() }
    }

    private func send(_ payload: [String: String], done: @escaping ([String: Any]) -> Void) {
        DispatchQueue.global().async {
            guard let body = try? JSONSerialization.data(withJSONObject: payload),
                  var line = String(data: body, encoding: .utf8) else {
                done([:])
                return
            }
            line.append("\n")
            let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            if fd < 0 {
                done([:])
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
                done([:])
                return
            }
            _ = line.withCString { Darwin.write(fd, $0, strlen($0)) }
            var buffer = [UInt8](repeating: 0, count: 65536)
            let n = Darwin.read(fd, &buffer, buffer.count)
            Darwin.close(fd)
            if n > 0, let reply = try? JSONSerialization.jsonObject(with: Data(buffer[0..<n])) as? [String: Any] {
                done(reply)
            } else {
                done([:])
            }
        }
    }
}
