//! Test-only stdio peer for stock Git (not an SSH server).
#[path = "src/upload.rs"]
mod upload;
use std::io::{self, Read, Write};
fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 2 || args[0] != "fixture" || args[1].as_bytes() != upload::COMMAND {
        return Err(io::Error::other("not the fixed fixture command"));
    }
    let mut out = io::stdout().lock();
    out.write_all(&upload::advertise())?;
    out.flush()?;
    let mut request = Vec::new();
    let mut byte = [0];
    while request.len() < 256 {
        io::stdin().read_exact(&mut byte)?;
        request.extend(byte);
        if upload::wanted(&request) {
            out.write_all(b"0008NAK\n")?;
            out.write_all(&std::fs::read(std::env::var_os("FIXTURE_PACK").unwrap())?)?;
            return out.flush();
        }
        if request.ends_with(b"0009done\n") {
            break;
        }
    }
    Err(io::Error::other("unsupported request"))
}
