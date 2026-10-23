use alacritty_terminal::vte::ansi::{Handler, Processor, Timeout};
use std::io::Read;
use std::time::Duration;

#[derive(Default)]
struct Collector {
    plain: String,
}

impl Handler for Collector {
    fn input(&mut self, c: char) {
        self.plain.push(c);
    }
}

impl Timeout for Collector {
    fn set_timeout(&mut self, _duration: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

fn main() {
    let mut proc: Processor<Collector> = Processor::new();
    let mut handler = Collector::default();
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes).unwrap();
    for b in &bytes {
        proc.advance(&mut handler, &[*b]);
    }
    let plain_len = handler.plain.trim().len();
    println!(
        "[alacritty] парсер OK: plain={plain_len} символов, байт на входе={}",
        bytes.len()
    );
    if plain_len > 0 {
        println!("[alacritty] PASS");
    } else {
        println!("[alacritty] FAIL");
        std::process::exit(1);
    }
}
