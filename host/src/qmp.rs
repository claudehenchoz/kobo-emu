//! QEMU's control socket, used for snapshots.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

pub struct Qmp {
    reader: BufReader<UnixStream>,
}

impl Qmp {
    pub fn connect(socket: &Path) -> Result<Qmp> {
        let stream = UnixStream::connect(socket).context("the emulator is not running")?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let mut qmp = Qmp { reader: BufReader::new(stream) };
        qmp.read()?; // greeting
        qmp.run("qmp_capabilities", json!({}))?;
        Ok(qmp)
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self.reader.read_line(&mut line).context("no answer from QEMU")? == 0 {
            bail!("QEMU closed the connection");
        }
        Ok(serde_json::from_str(&line)?)
    }

    pub fn run(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let request = json!({ "execute": command, "arguments": arguments });
        self.reader.get_mut().write_all(format!("{request}\n").as_bytes())?;
        loop {
            let mut reply = self.read()?;
            if let Some(value) = reply.get_mut("return") {
                return Ok(value.take());
            }
            if let Some(error) = reply.get("error") {
                bail!("QEMU: {command}: {}", error["desc"].as_str().unwrap_or("failed"));
            }
        }
    }

    /// Writes the complete machine state to a file. The machine must be stopped.
    pub fn save_state(&mut self, file: &Path) -> Result<()> {
        self.run("migrate-set-parameters", json!({ "max-bandwidth": 1u64 << 40 }))?;
        self.run("migrate", json!({ "uri": format!("exec:cat > {}", crate::shell_quote(&file.display().to_string())) }))?;
        loop {
            let info = self.run("query-migrate", json!({}))?;
            match info["status"].as_str() {
                Some("completed") => return Ok(()),
                Some("failed" | "cancelled") => {
                    bail!("cannot save the machine: {}", info["error-desc"].as_str().unwrap_or("unknown error"))
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}
