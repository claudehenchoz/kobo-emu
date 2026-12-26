//! Talks to the agent in the guest (guest/guest.c) over a virtio port.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

use crate::shm::{Hdr, Shm};

const RUN: u32 = 1;
const STDIN: u32 = 2;
const STDIN_EOF: u32 = 3;
const KILL: u32 = 4;
const OUTPUT: u32 = 1;
const EXIT: u32 = 2;

pub struct Agent {
    stream: UnixStream,
    /// Tells our replies from those to an earlier client that gave up.
    request: u32,
    _awake: Awake,
}

/// Keeps the device from sleeping.
pub struct Awake {
    shm: Shm,
    /// Held so that only one command talks to the agent at a time, and while
    /// the device must stay awake.
    _lock: File,
}

impl Awake {
    pub fn hold(dir: &Path) -> Result<Awake> {
        let lock = File::create(dir.join("agent.lock"))?;
        // SAFETY: plain flock on a descriptor we own.
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
        let awake = Awake { shm: Shm::open(&dir.join("shm"))?, _lock: lock };
        awake.shm.hold_awake()?;
        Ok(awake)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.shm.set(Hdr::StayAwake, 0);
    }
}

impl Agent {
    pub fn connect(dir: &Path) -> Result<Agent> {
        let awake = Awake::hold(dir)?;
        let stream = UnixStream::connect(dir.join("agent.sock")).context("the emulator is not running")?;
        let request = SystemTime::now().duration_since(UNIX_EPOCH)?.subsec_nanos() ^ std::process::id();
        let mut agent = Agent { stream, request, _awake: awake };
        // Only does something if an abandoned command still runs.
        agent.send(KILL, &[])?;
        Ok(agent)
    }

    fn send(&mut self, kind: u32, data: &[u8]) -> Result<()> {
        self.stream.write_all(&kind.to_le_bytes())?;
        self.stream.write_all(&self.request.to_le_bytes())?;
        self.stream.write_all(&(data.len() as u32).to_le_bytes())?;
        Ok(self.stream.write_all(data)?)
    }

    fn receive(&mut self) -> Result<(u32, u32, Vec<u8>)> {
        let mut head = [0u8; 12];
        self.stream.read_exact(&mut head)?;
        let word = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
        let len = word(8) as usize;
        if len > 1 << 20 {
            bail!("garbled reply from the guest agent");
        }
        let mut data = vec![0u8; len];
        self.stream.read_exact(&mut data)?;
        Ok((word(0), word(4), data))
    }

    /// Runs a shell command and returns its exit status. Stdin goes out in
    /// pieces the guest reads as they come.
    pub fn run(&mut self, command: &str, stdin: &mut dyn Read, output: &mut dyn Write, limit: Duration) -> Result<i32> {
        let deadline = Instant::now() + limit;
        self.stream.set_read_timeout(Some(limit))?;
        self.send(RUN, command.as_bytes())?;
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = stdin.read(&mut buf)?;
            if n == 0 {
                break;
            }
            self.send(STDIN, &buf[..n])?;
        }
        self.send(STDIN_EOF, &[])?;
        loop {
            if Instant::now() > deadline {
                bail!("no answer from the guest within {} s", limit.as_secs());
            }
            match self.receive().context("no answer from the guest agent")? {
                (_, request, _) if request != self.request => {}
                (OUTPUT, _, data) => output.write_all(&data)?,
                (EXIT, _, data) => return Ok(i32::from_le_bytes(data[..4].try_into()?)),
                (kind, ..) => bail!("unexpected frame {kind} from the guest agent"),
            }
        }
    }
}
