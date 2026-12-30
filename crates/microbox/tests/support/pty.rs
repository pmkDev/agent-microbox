//! A pseudo terminal: a test types on one side what microbox reads on the other, and sees what a
//! user would see.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::fs::{Mode, OFlags};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize};

pub struct Pty {
    user: File,
    /// The device that microbox opens.
    pub device: PathBuf,
    /// Keeps the device open, so that it stays when microbox closes it.
    held: OwnedFd,
    screen: Arc<Mutex<Vec<u8>>>,
}

impl Pty {
    pub fn new() -> Self {
        let user = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
        grantpt(&user).unwrap();
        unlockpt(&user).unwrap();
        let device = PathBuf::from(ptsname(&user, Vec::new()).unwrap().into_string().unwrap());
        let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
        let held = rustix::fs::open(&device, flags, Mode::empty()).unwrap();
        let screen = Arc::new(Mutex::new(Vec::new()));
        let mut reader = File::from(user.try_clone().unwrap());
        let shown = Arc::clone(&screen);
        std::thread::spawn(move || {
            let mut bytes = [0; 256];
            while let Ok(n @ 1..) = reader.read(&mut bytes) {
                shown.lock().unwrap().extend_from_slice(&bytes[..n]);
            }
        });
        Self {
            user: File::from(user),
            device,
            held,
            screen,
        }
    }

    /// Makes the terminal `columns` wide. A new one does not say how wide it is.
    pub fn resize(&self, columns: u16) {
        let size = Winsize {
            ws_row: 50,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&self.held, size).unwrap();
    }

    /// The device, for the stdin of a child process.
    pub fn stdin(&self) -> std::process::Stdio {
        self.held.try_clone().unwrap().into()
    }

    /// Everything the terminal has shown so far.
    pub fn screen(&self) -> String {
        String::from_utf8_lossy(&self.screen.lock().unwrap()).into_owned()
    }

    /// Waits until the terminal shows `text`, then types `keys`. A user types only when asked,
    /// too; before that the echo is still on.
    pub fn answer(&self, text: &str, keys: &str) {
        self.wait_for(text);
        self.typed(keys);
    }

    /// Types `keys` at once.
    pub fn typed(&self, keys: &str) {
        (&self.user).write_all(keys.as_bytes()).unwrap();
    }

    pub fn wait_for(&self, text: &str) {
        self.wait_until(text, 1);
    }

    /// Waits until the terminal has shown `text` `times` times.
    pub fn wait_until(&self, text: &str, times: usize) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.screen().matches(text).count() < times {
            assert!(Instant::now() < deadline, "never shown: {}", self.screen());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The settings of the terminal, to compare before and after.
    pub fn settings(&self) -> String {
        format!("{:?}", tcgetattr(&self.held).unwrap())
    }

    pub fn echoes(&self) -> bool {
        let modes = tcgetattr(&self.held).unwrap().local_modes;
        modes.contains(LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG)
    }
}
