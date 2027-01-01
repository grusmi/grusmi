use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use stock_mcp::Stock;

fn serve(stock: &Stock) -> io::Result<()> {
    let mut answers = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        if let Some(answer) = stock.answer(&line?) {
            writeln!(answers, "{answer}")?;
            answers.flush()?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let Some(folder) = std::env::args_os().nth(1) else {
        eprintln!("usage: stock-mcp <folder with stock.txt>");
        return ExitCode::from(2);
    };
    match serve(&Stock::in_folder(PathBuf::from(folder))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("stock-mcp: {error}");
            ExitCode::FAILURE
        }
    }
}
