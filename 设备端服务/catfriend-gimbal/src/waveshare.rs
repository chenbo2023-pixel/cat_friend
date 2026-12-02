use serde::{Deserialize, Serialize};
use serialport::{ClearBuffer, SerialPort, TTYPort};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    time::{Duration, Instant},
};

pub const READ_TICK: Duration = Duration::from_millis(25);
const MAX_LINE: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct Angles {
    pub pan: f64,
    pub tilt: f64,
}

impl Angles {
    pub fn within(self, target: Self, tolerance: f64) -> bool {
        (self.pan - target.pan).abs() <= tolerance && (self.tilt - target.tilt).abs() <= tolerance
    }
}

#[derive(Deserialize)]
struct Frame {
    #[serde(rename = "T")]
    kind: u16,
    #[serde(flatten)]
    angles: Option<Angles>,
}

#[derive(Default)]
struct Decoder {
    line: Vec<u8>,
    pending: VecDeque<Angles>,
    overlong: bool,
    ignored: u64,
}

impl Decoder {
    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                let frame = (!self.overlong)
                    .then(|| serde_json::from_slice::<Frame>(&self.line).ok())
                    .flatten();
                match frame {
                    Some(Frame {
                        kind: 1001,
                        angles: Some(angles),
                    }) if angles.pan.is_finite() && angles.tilt.is_finite() => {
                        self.pending.push_back(angles);
                    }
                    _ => self.ignored += 1,
                }
                self.line.clear();
                self.overlong = false;
            } else if !self.overlong {
                if self.line.len() == MAX_LINE {
                    self.line.clear();
                    self.overlong = true;
                } else {
                    self.line.push(byte);
                }
            }
        }
    }
}

pub struct Link {
    port: TTYPort,
    decoder: Decoder,
}

impl Link {
    pub fn open(device: &str) -> serialport::Result<Self> {
        let port = serialport::new(device, 115_200)
            .timeout(READ_TICK)
            .open_native()?;
        Ok(Self {
            port,
            decoder: Decoder::default(),
        })
    }

    fn send(&mut self, message: &impl Serialize) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(message)?;
        bytes.push(b'\n');
        self.port.write_all(&bytes)
    }

    pub fn enable_feedback(&mut self) -> io::Result<()> {
        self.send(&serde_json::json!({"T":142,"cmd":50}))?;
        self.send(&serde_json::json!({"T":131,"cmd":1}))
    }

    pub fn new_feedback_window(&mut self) -> io::Result<()> {
        // Only at operation boundaries. Never flush during line assembly.
        self.port.clear(ClearBuffer::Input)?;
        self.decoder.line.clear();
        self.decoder.pending.clear();
        self.decoder.overlong = false;
        Ok(())
    }

    pub fn send_target(&mut self, target: Angles, speed: u16, acceleration: u16) -> io::Result<()> {
        self.send(&serde_json::json!({
            "T":133,"X":target.pan,"Y":target.tilt,"SPD":speed,"ACC":acceleration
        }))?;
        self.port.flush()
    }

    pub fn send_jog(&mut self, target: Angles, speed: u16) -> io::Result<()> {
        self.send(&serde_json::json!({
            "T":134,"X":target.pan,"Y":target.tilt,"SX":speed,"SY":speed
        }))?;
        self.port.flush()
    }

    pub fn send_stop(&mut self) -> io::Result<()> {
        self.send(&serde_json::json!({"T":135}))?;
        self.port.flush()
    }

    pub fn next(&mut self, deadline: Instant) -> io::Result<Option<Angles>> {
        let mut chunk = [0; 512];
        while Instant::now() < deadline {
            if let Some(angles) = self.decoder.pending.pop_front() {
                return Ok(Some(angles));
            }
            match self.port.read(&mut chunk) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(n) => self.decoder.feed(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::WouldBlock
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    pub fn ignored_lines(&self) -> u64 {
        self.decoder.ignored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_and_combined_frames_and_ignores_other_messages() {
        let mut d = Decoder::default();
        d.feed(b"{\"T\":1001,\"pan\":-1");
        assert!(d.pending.is_empty());
        d.feed(b".5,\"tilt\":2,\"v\":12.1}\r\n{\"T\":133,\"X\":0}\n{\"T\":1001,\"pan\":5,\"tilt\":6}\n");
        assert_eq!(
            d.pending.pop_front(),
            Some(Angles {
                pan: -1.5,
                tilt: 2.0
            })
        );
        assert_eq!(
            d.pending.pop_front(),
            Some(Angles {
                pan: 5.0,
                tilt: 6.0
            })
        );
        assert_eq!(d.ignored, 1);
    }

    #[test]
    fn recovers_after_bad_lines_and_discards_the_entire_overlong_line() {
        let mut d = Decoder::default();
        d.feed(b"\xff\n{\"T\":1001,\"pan\":5}\n{\"T\":1001,\"pan\":1e999,\"tilt\":2}\n");
        d.feed(&[b'x'; MAX_LINE + 1]);
        d.feed(b"{\"T\":1001,\"pan\":0,\"tilt\":0}\n{\"T\":1001,\"pan\":2,\"tilt\":3}\n");
        assert_eq!(
            d.pending.pop_front(),
            Some(Angles {
                pan: 2.0,
                tilt: 3.0
            })
        );
        assert!(d.pending.is_empty());
        assert_eq!(d.ignored, 4);
    }
}
