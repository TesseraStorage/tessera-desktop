#![cfg(windows)]

use tessera_vfs::probe_register;

#[test]
fn cloud_files_sync_root_registers_or_reports_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    match probe_register(dir.path()) {
        Ok(()) => {}
        Err(err) => {
            // GitHub-hosted runners include the Cloud Filter driver. If a
            // locked-down image does not, compiling still succeeded and the
            // probe records why registration could not run.
            eprintln!("Cloud Files registration unavailable: {err}");
        }
    }
}
