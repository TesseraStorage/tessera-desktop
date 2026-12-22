import FileProvider
import Foundation

let domain = NSFileProviderDomain(
    identifier: NSFileProviderDomainIdentifier("storage.tessera.desktop.drive"),
    displayName: "Tessera"
)
let removing = CommandLine.arguments.dropFirst().contains("remove")
let group = DispatchGroup()
group.enter()
var failed = false
if removing {
    NSFileProviderManager.remove(domain) { error in
        if error != nil {
            failed = true
        }
        group.leave()
    }
} else {
    NSFileProviderManager.add(domain) { error in
        if error != nil {
            failed = true
        }
        group.leave()
    }
}
_ = group.wait(timeout: .now() + 15)
exit(failed ? 1 : 0)
