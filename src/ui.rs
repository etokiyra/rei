use std::io::{self, IsTerminal, Write};

use anyhow::{Result, bail};
use comfy_table::{Cell, ContentArrangement, Table, presets::UTF8_FULL};
use owo_colors::OwoColorize;

pub const MAGENTA: (u8, u8, u8) = (212, 92, 146);
pub const CYAN: (u8, u8, u8) = (86, 182, 194);
pub const GREEN: (u8, u8, u8) = (126, 186, 122);
pub const YELLOW: (u8, u8, u8) = (214, 182, 106);
pub const RED: (u8, u8, u8) = (219, 107, 107);
pub const DIM: (u8, u8, u8) = (128, 128, 136);

pub fn init(no_color: bool) {
    let color = !no_color && std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal();
    owo_colors::set_override(color);
}

pub fn brand(text: &str) -> String {
    text.truecolor(MAGENTA.0, MAGENTA.1, MAGENTA.2)
        .bold()
        .to_string()
}

pub fn dim(text: &str) -> String {
    text.truecolor(DIM.0, DIM.1, DIM.2).to_string()
}

pub fn green(text: &str) -> String {
    text.truecolor(GREEN.0, GREEN.1, GREEN.2).to_string()
}

pub fn yellow(text: &str) -> String {
    text.truecolor(YELLOW.0, YELLOW.1, YELLOW.2).to_string()
}

pub fn red(text: &str) -> String {
    text.truecolor(RED.0, RED.1, RED.2).bold().to_string()
}

pub fn cyan(text: &str) -> String {
    text.truecolor(CYAN.0, CYAN.1, CYAN.2).to_string()
}

pub fn header() {
    println!(
        "{} {}",
        brand("rei"),
        dim(concat!("v", env!("CARGO_PKG_VERSION")))
    );
}

pub fn section(title: &str) {
    println!("\n{} {}", brand("::"), title.bold());
}

pub fn ok(msg: &str) {
    println!("{} {}", green("ok"), msg);
}

pub fn warn(msg: &str) {
    eprintln!("{} {}", yellow("warning:"), msg);
}

pub fn error(msg: &str) {
    eprintln!("{} {}", red("error:"), msg);
}

pub fn info(msg: &str) {
    println!("{} {}", cyan("->"), msg);
}

pub fn human_size(bytes: i64) -> String {
    if bytes <= 0 {
        return "0 B".to_string();
    }
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", units[unit])
    } else if value >= 100.0 {
        format!("{value:.0} {}", units[unit])
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

pub fn human_time(ts: i64) -> String {
    if ts <= 0 {
        return "-".to_string();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "-".to_string())
}

pub fn terminal_width() -> u16 {
    terminal_size::terminal_size()
        .map(|(w, _)| w.0)
        .unwrap_or(100)
        .max(60)
}

pub fn new_table(headers: &[&str]) -> Table {
    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_width(terminal_width());
    table.set_header(headers.iter().map(|h| Cell::new(*h)).collect::<Vec<_>>());
    table
}

pub fn print_table(table: &Table) {
    println!("{table}");
}

pub fn prompt(prompt: &str) -> String {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    line.trim().to_string()
}

pub fn prompt_secret(text: &str) -> String {
    // Used only for the optional "type the package name" gate. It is not a
    // password; keeping it visible is fine.
    prompt(text)
}

pub fn confirm(text: &str, default: bool) -> bool {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let answer = prompt(&format!("{} {} ", text.bold(), hint));
        let answer = answer.trim().to_lowercase();
        if answer.is_empty() {
            return default;
        }
        match answer.as_str() {
            "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => warn("please answer y or n"),
        }
    }
}

pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub fn require_root(command: &str) -> Result<()> {
    if !is_root() {
        bail!("{command} needs root; run it with sudo");
    }
    Ok(())
}
