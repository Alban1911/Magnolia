#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod single_instance;
mod window;

fn main() {
    if !single_instance::claim_single_instance() {
        return;
    }
    let url = magnolia::ui::start(&magnolia::state_dir()).expect("failed to start the local server");
    window::run(&url)
}
