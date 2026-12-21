// 发布版 Windows 不显示控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    rustkodo_app_lib::run()
}
