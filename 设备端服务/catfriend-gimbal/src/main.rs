mod waveshare;

use clap::{Args, Parser, Subcommand};
use serde_json::json;
use std::{
    io,
    process::ExitCode,
    time::{Duration, Instant},
};
use waveshare::{Angles, Link};

#[derive(Parser)]
#[command(about = "Read or move a Waveshare gimbal over the local GPIO UART")]
struct Cli {
    #[arg(long, global = true, default_value = "/dev/serial0")]
    port: String,
    #[arg(long, global = true, default_value_t = 3000, value_parser = clap::value_parser!(u64).range(100..=30_000))]
    timeout_ms: u64,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read one valid angle sample without moving the gimbal.
    Status {
        /// Explicitly configure and enable the factory telemetry stream.
        #[arg(long)]
        enable_feedback: bool,
    },
    /// Move once to an absolute target and wait for measured arrival.
    Move(MoveArgs),
    /// Send one absolute target without waiting for measured arrival.
    Track(MoveArgs),
    /// Write a Waveshare joystick target without waiting for feedback.
    Aim(AimArgs),
    /// Start a Waveshare directional move at the given servo speed.
    Jog(JogArgs),
    /// Stop directional movement at the current angles.
    Stop,
}

#[derive(Args)]
struct JogArgs {
    #[command(flatten)]
    aim: AimArgs,
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=2500))]
    jog_speed: u16,
}

#[derive(Args)]
struct AimArgs {
    #[arg(long, allow_negative_numbers = true, value_parser = finite)]
    pan: f64,
    #[arg(long, allow_negative_numbers = true, value_parser = finite)]
    tilt: f64,
    #[arg(long, value_name = "MIN:MAX", value_parser = range, require_equals = true)]
    pan_range: Range,
    #[arg(long, value_name = "MIN:MAX", value_parser = range, require_equals = true)]
    tilt_range: Range,
}

#[derive(Args)]
struct MoveArgs {
    #[command(flatten)]
    aim: AimArgs,
    #[arg(long, value_parser = positive)]
    max_step: f64,
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    speed: u16,
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    acceleration: u16,
}

#[derive(Clone, Copy)]
struct Range(f64, f64);

impl Range {
    fn contains(self, value: f64) -> bool {
        (self.0..=self.1).contains(&value)
    }
}

fn finite(s: &str) -> Result<f64, String> {
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| "expected a finite number".into())
}

fn positive(s: &str) -> Result<f64, String> {
    let value = finite(s)?;
    if value > 0.0 {
        Ok(value)
    } else {
        Err("expected a positive number".into())
    }
}

fn range(s: &str) -> Result<Range, String> {
    let (a, b) = s.split_once(':').ok_or("expected MIN:MAX")?;
    let lo = finite(a)?;
    let hi = finite(b)?;
    if lo < hi {
        Ok(Range(lo, hi))
    } else {
        Err("MIN must be lower than MAX".into())
    }
}

impl AimArgs {
    fn target(&self) -> Angles {
        Angles {
            pan: self.pan,
            tilt: self.tilt,
        }
    }

    fn within_limits(&self, angles: Angles) -> bool {
        self.pan_range.contains(angles.pan) && self.tilt_range.contains(angles.tilt)
    }

    fn limits_within_factory_bounds(&self) -> bool {
        Range(-180.0, 180.0).contains(self.pan_range.0)
            && Range(-180.0, 180.0).contains(self.pan_range.1)
            && Range(-30.0, 90.0).contains(self.tilt_range.0)
            && Range(-30.0, 90.0).contains(self.tilt_range.1)
    }

    fn target_rejection(&self) -> Option<&'static str> {
        if !self.limits_within_factory_bounds() {
            Some("limits_outside_factory_bounds")
        } else if !self.within_limits(self.target()) {
            Some("target_outside_limits")
        } else {
            None
        }
    }
}

struct Arrival {
    target: Angles,
    tolerance: f64,
    streak: u8,
}

impl Arrival {
    fn observe(&mut self, angles: Angles) -> bool {
        self.streak = if angles.within(self.target, self.tolerance) {
            self.streak.saturating_add(1)
        } else {
            0
        };
        self.streak >= 3
    }
}

fn outcome(
    status: &str,
    reason: Option<&str>,
    actual: Option<Angles>,
    target: Option<Angles>,
    ignored_lines: u64,
) {
    println!(
        "{}",
        json!({
            "status": status, "reason": reason, "actual": actual, "target": target,
            "ignored_lines": ignored_lines
        })
    );
}

fn run(cli: Cli) -> Result<u8, Box<dyn std::error::Error>> {
    let motion = match &cli.command {
        Command::Move(args) => Some((args, true)),
        Command::Track(args) => Some((args, false)),
        Command::Status { .. } => None,
        Command::Aim(args) => {
            let target = args.target();
            if let Some(reason) = args.target_rejection() {
                outcome("rejected", Some(reason), None, Some(target), 0);
                return Ok(3);
            }
            let mut link = Link::open(&cli.port)?;
            link.send_target(target, 0, 128)?;
            outcome("sent", None, None, Some(target), 0);
            return Ok(0);
        }
        Command::Jog(args) => {
            let target = args.aim.target();
            if let Some(reason) = args.aim.target_rejection() {
                outcome("rejected", Some(reason), None, Some(target), 0);
                return Ok(3);
            }
            let mut link = Link::open(&cli.port)?;
            link.send_jog(target, args.jog_speed)?;
            outcome("sent", None, None, Some(target), 0);
            return Ok(0);
        }
        Command::Stop => {
            Link::open(&cli.port)?.send_stop()?;
            outcome("stopped", None, None, None, 0);
            return Ok(0);
        }
    };
    if let Some((args, _)) = motion {
        if let Some(reason) = args.aim.target_rejection() {
            outcome("rejected", Some(reason), None, Some(args.aim.target()), 0);
            return Ok(3);
        }
    }

    let timeout = Duration::from_millis(cli.timeout_ms);
    let mut link = Link::open(&cli.port)?;
    if matches!(
        cli.command,
        Command::Status {
            enable_feedback: true
        }
    ) {
        link.enable_feedback()?;
    }
    link.new_feedback_window()?;
    let initial = link.next(Instant::now() + timeout)?;
    let Some((args, wait_for_arrival)) = motion else {
        let (status, reason, code) = if initial.is_some() {
            ("ok", None, 0)
        } else {
            ("timeout", Some("no_feedback"), 2)
        };
        outcome(status, reason, initial, None, link.ignored_lines());
        return Ok(code);
    };

    let target = args.aim.target();
    let Some(start) = initial else {
        outcome(
            "timeout",
            Some("no_initial_feedback"),
            None,
            Some(target),
            link.ignored_lines(),
        );
        return Ok(2);
    };
    let reason = if !args.aim.within_limits(start) {
        Some("start_outside_limits")
    } else if !start.within(target, args.max_step) {
        Some("step_exceeds_limit")
    } else {
        None
    };
    if let Some(reason) = reason {
        outcome(
            "rejected",
            Some(reason),
            Some(start),
            Some(target),
            link.ignored_lines(),
        );
        return Ok(3);
    }
    // A tracking target can supersede a previous move even when it matches
    // the current position. Always write it to replace the previous goal.
    if wait_for_arrival && start.within(target, 0.1) {
        outcome(
            "already_at_target",
            None,
            Some(start),
            Some(target),
            link.ignored_lines(),
        );
        return Ok(0);
    }

    let motion_io_error = |e| {
        io::Error::other(format!(
            "motion or feedback I/O failed; the gimbal may have received the target: {e}"
        ))
    };
    link.send_target(target, args.speed, args.acceleration)
        .map_err(motion_io_error)?;
    if !wait_for_arrival {
        outcome(
            "sent",
            None,
            Some(start),
            Some(target),
            link.ignored_lines(),
        );
        return Ok(0);
    }

    // Drop locally queued feedback before waiting for arrival. T=1001 has no
    // sequence ID, so a frame in flight may still have been sampled earlier.
    link.new_feedback_window().map_err(motion_io_error)?;
    let deadline = Instant::now() + timeout;
    let displacement = (start.pan - target.pan)
        .abs()
        .max((start.tilt - target.tilt).abs());
    // A pre-command measurement must not satisfy even a very small move.
    let mut arrival = Arrival {
        target,
        tolerance: 2.0_f64.min(displacement / 2.0),
        streak: 0,
    };
    let mut last = None;
    while let Some(angles) = link.next(deadline).map_err(motion_io_error)? {
        last = Some(angles);
        if arrival.observe(angles) {
            outcome("arrived", None, last, Some(target), link.ignored_lines());
            return Ok(0);
        }
    }
    let reason = if last.is_some() {
        "position_not_confirmed"
    } else {
        "no_feedback_after_move"
    };
    outcome(
        "timeout",
        Some(reason),
        last,
        Some(target),
        link.ignored_lines(),
    );
    Ok(2)
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("catfriend-gimbal: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrival_needs_both_axes_in_three_consecutive_samples() {
        let goal = Angles {
            pan: 6.0,
            tilt: 1.0,
        };
        let mut a = Arrival {
            target: goal,
            tolerance: 2.0,
            streak: 0,
        };
        assert!(!a.observe(goal));
        assert!(!a.observe(goal));
        assert!(!a.observe(Angles {
            pan: goal.pan,
            tilt: 3.1
        }));
        assert!(!a.observe(goal));
        assert!(!a.observe(goal));
        assert!(a.observe(goal));
    }
}
