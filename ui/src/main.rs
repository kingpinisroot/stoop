fn main() -> iced::Result {
    match std::env::args().nth(1).as_deref() {
        Some("--version" | "-V") => println!("stoop-ui {}", env!("CARGO_PKG_VERSION")),
        Some(_) => println!("stoop-ui {}\n\nThe control center for stoop. It has no options.", env!("CARGO_PKG_VERSION")),
        None => return stoop_ui::app::run(),
    }
    Ok(())
}
