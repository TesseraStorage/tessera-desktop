import FileProvider
import Foundation

let domain = NSFileProviderDomain(
    identifier: NSFileProviderDomainIdentifier("storage.tessera.desktop.drive"),
    displayName: "Tessera"
)
let args = Array(CommandLine.arguments.dropFirst())
let removing = args.contains("remove")
let wantsURL = args.contains("url")
let wantsSignal = args.contains("signal")

func logError(_ error: Error) {
    let ns = error as NSError
    let line = "\(ns.domain) \(ns.code) \(ns.localizedDescription)\n"
    if let data = line.data(using: .utf8) {
        FileHandle.standardError.write(data)
    }
}

func alreadyExists(_ error: Error) -> Bool {
    let text = (error as NSError).localizedDescription.lowercased()
    return text.contains("already exists") || text.contains("already added") || text.contains("domain exists")
}

func waitFor(_ work: (@escaping (Error?) -> Void) -> Void) -> Bool {
    let group = DispatchGroup()
    group.enter()
    var failed = false
    work { error in
        if let error {
            if alreadyExists(error) {
                failed = false
            } else {
                logError(error)
                failed = true
            }
        }
        group.leave()
    }
    let finished = group.wait(timeout: .now() + 15) == .success
    if !finished {
        let line = "The Finder drive did not finish in time.\n"
        if let data = line.data(using: .utf8) {
            FileHandle.standardError.write(data)
        }
        exit(1)
    }
    return !failed
}

if wantsURL {
    guard let manager = NSFileProviderManager(for: domain) else {
        exit(1)
    }
    let group = DispatchGroup()
    group.enter()
    var printed = false
    manager.getUserVisibleURL(for: .rootContainer) { url, error in
        if let error {
            logError(error)
        }
        if let url {
            print(url.path)
            printed = true
        }
        group.leave()
    }
    if group.wait(timeout: .now() + 15) != .success || !printed {
        exit(1)
    }
    exit(0)
}

if wantsSignal {
    let ok = waitFor { done in
        guard let manager = NSFileProviderManager(for: domain) else {
            done(NSError(domain: "TesseraDrive", code: 1, userInfo: [NSLocalizedDescriptionKey: "The Finder drive is not available."]))
            return
        }
        manager.signalEnumerator(for: .workingSet, completionHandler: done)
    }
    exit(ok ? 0 : 1)
}

let ok: Bool
if removing {
    ok = waitFor { done in
        NSFileProviderManager.remove(domain, completionHandler: done)
    }
} else {
    ok = waitFor { done in
        NSFileProviderManager.add(domain, completionHandler: done)
    }
}
exit(ok ? 0 : 1)
