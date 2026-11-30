// `confirm` and `dismiss` go together in `allow-confirm` (permissions/confirm.toml): whoever can
// open the dialog can close it.
// `log` is separate (`allow-log`): the log is for the page that shows it, not for every page.
const COMMANDS: &[&str] = &["hello", "respond", "log"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).build();
}
