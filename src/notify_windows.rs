//! Windows toast notifications. Without an installer there is no app identity of
//! our own, so they are posted under PowerShell's.

use tauri_winrt_notification::Toast;

pub fn setup() {}

pub fn send(title: &str, subtitle: &str, body: &str) -> bool {
    Toast::new(Toast::POWERSHELL_APP_ID)
        .title(&format!("{subtitle} · {title}"))
        .text1(body)
        .show()
        .is_ok()
}
