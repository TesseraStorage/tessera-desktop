//! Application menu for Windows and Linux. macOS keeps the system menu.

use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{AppHandle, Emitter, Manager, Runtime};

pub fn install<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let upload = MenuItemBuilder::with_id("upload", "Upload…")
            .accelerator("CmdOrCtrl+U")
            .build(app)?;
        let new_folder = MenuItemBuilder::with_id("new-folder", "New folder")
            .accelerator("CmdOrCtrl+Shift+N")
            .build(app)?;
        let sign_out = MenuItemBuilder::with_id("sign-out", "Sign out").build(app)?;
        let quit = PredefinedMenuItem::quit(app, Some("Quit Tessera"))?;
        let file = SubmenuBuilder::new(app, "File")
            .item(&new_folder)
            .item(&upload)
            .separator()
            .item(&sign_out)
            .separator()
            .item(&quit)
            .build()?;

        let undo = PredefinedMenuItem::undo(app, None)?;
        let redo = PredefinedMenuItem::redo(app, None)?;
        let cut = PredefinedMenuItem::cut(app, None)?;
        let copy = PredefinedMenuItem::copy(app, None)?;
        let paste = PredefinedMenuItem::paste(app, None)?;
        let select_all = PredefinedMenuItem::select_all(app, None)?;
        let edit = SubmenuBuilder::new(app, "Edit")
            .item(&undo)
            .item(&redo)
            .separator()
            .item(&cut)
            .item(&copy)
            .item(&paste)
            .item(&select_all)
            .build()?;

        let search = MenuItemBuilder::with_id("search", "Search")
            .accelerator("CmdOrCtrl+K")
            .build(app)?;
        let list = MenuItemBuilder::with_id("list", "List")
            .accelerator("CmdOrCtrl+1")
            .build(app)?;
        let grid = MenuItemBuilder::with_id("grid", "Grid")
            .accelerator("CmdOrCtrl+2")
            .build(app)?;
        let details = MenuItemBuilder::with_id("details", "Details").build(app)?;
        let settings = MenuItemBuilder::with_id("settings", "Settings")
            .accelerator("CmdOrCtrl+,")
            .build(app)?;
        let view = SubmenuBuilder::new(app, "View")
            .item(&search)
            .separator()
            .item(&list)
            .item(&grid)
            .item(&details)
            .separator()
            .item(&settings)
            .build()?;

        let menu = MenuBuilder::new(app)
            .item(&file)
            .item(&edit)
            .item(&view)
            .build()?;
        app.set_menu(menu)?;
        Ok(())
    }
}

pub fn on_event<R: Runtime>(app: &AppHandle<R>, id: &str) {
    match id {
        "upload" | "new-folder" | "search" | "list" | "grid" | "details" | "settings"
        | "sign-out" => {
            let _ = app.emit("menu-action", id);
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }
        _ => {}
    }
}
