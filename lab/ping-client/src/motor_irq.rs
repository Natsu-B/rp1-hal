use super::Result;
use rp1_linux::Firmware;
use std::{
    fs::OpenOptions,
    io::{BufWriter, Write},
    time::Duration,
};

// Only the firmware uses PERIOD_US.
#[allow(dead_code)]
#[path = "../../motor-irq-baseline/trace.rs"]
mod trace;

pub fn run(args: &[String]) -> Result<()> {
    match args {
        [mode] if mode == "start" => {
            let fw = Firmware::open()?;
            let generation = fw.wait_ready(Duration::from_secs(10))?;
            println!("MOTOR_IRQ_READY generation={generation}");
        }
        [mode, path] if mode == "read" => {
            let fw = Firmware::open()?;
            fw.wait_ready(Duration::from_secs(10))?;
            let block = fw.block::<trace::Trace>("trace")?;
            let file = OpenOptions::new().write(true).create_new(true).open(path)?;
            let mut output = BufWriter::new(file);
            block.read_with(|reader| -> Result<()> {
                let mut words = [0; 1024];
                for offset in (0..trace::WORDS).step_by(words.len()) {
                    let count = words.len().min(trace::WORDS - offset);
                    reader
                        .read_words(offset, &mut words[..count])
                        .map_err(rp1_linux::Error::from)?;
                    for word in &words[..count] {
                        output.write_all(&word.to_le_bytes())?;
                    }
                }
                Ok(())
            })??;
            output.flush()?;
        }
        _ => return Err("usage: ping-client --alarm-baseline start|read trace.bin".into()),
    }
    Ok(())
}
