// Release builds on Windows are a GUI program (no console window); debug builds keep the console for the log.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    lancer::run()
}
