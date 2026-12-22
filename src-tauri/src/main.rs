#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--agentlens-hook") {
        let hook_args: Vec<String> = args.into_iter().skip(2).collect();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            agentlens_lib::hooks::collect_cli(&hook_args);
        }));
        std::process::exit(0);
    }
    agentlens_lib::run();
}
