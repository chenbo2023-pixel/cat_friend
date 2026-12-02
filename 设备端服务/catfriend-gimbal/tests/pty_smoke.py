#!/usr/bin/env python3
"""Run the catfriend-gimbal CLI against a Linux pseudo-terminal."""

import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import pty
import select
import subprocess
import time
import tty


TIMEOUT_MS = 1500
START = (0, 0)
TARGET = (6, -4)
PAN_ONLY = (TARGET[0], 2)
MOVE_FRAME = {"T": 133, "X": TARGET[0], "Y": TARGET[1], "SPD": 10, "ACC": 10}


def sample(angles):
    pan, tilt = angles
    return json.dumps({"T": 1001, "pan": pan, "tilt": tilt}).encode("ascii") + b"\n"


def motion_args(angles, command="move"):
    pan, tilt = angles
    return [
        command, f"--pan={pan}", f"--tilt={tilt}",
        "--pan-range=-20:20", "--tilt-range=-20:20", "--max-step", "8",
        "--speed", "10", "--acceleration", "10",
    ]


class Peer:
    def __init__(self, master, process):
        self.master = master
        self.process = process
        self.deadline = time.monotonic() + 2 * TIMEOUT_MS / 1000 + 2
        self.wire = bytearray()
        self.stdout = bytearray()
        self.stderr = bytearray()
        self.readers = {
            master: self.wire,
            process.stdout.fileno(): self.stdout,
            process.stderr.fileno(): self.stderr,
        }
        for fd in self.readers:
            os.set_blocking(fd, False)

    def require(self, condition, message):
        if not condition:
            raise AssertionError(
                f"{message}; exit={self.process.poll()}, serial={bytes(self.wire)!r}, "
                f"stdout={bytes(self.stdout)!r}, stderr={bytes(self.stderr)!r}"
            )

    def remaining(self):
        remaining = self.deadline - time.monotonic()
        self.require(remaining > 0, "PTY harness deadline expired")
        return remaining

    def read(self, timeout):
        ready, _, _ = select.select(list(self.readers), [], [], timeout)
        for fd in ready:
            try:
                chunk = os.read(fd, 4096)
            except BlockingIOError:
                continue
            if not chunk:
                del self.readers[fd]
                continue
            buf = self.readers[fd]
            buf.extend(chunk)
            self.require(len(buf) <= 65536, "Unexpectedly large CLI output")
        return bool(ready)

    def pump(self, seconds):
        end = time.monotonic() + seconds
        while self.process.poll() is None:
            left = end - time.monotonic()
            if left <= 0:
                break
            self.read(min(left, self.remaining(), 0.02))

    def send(self, data):
        while data and self.process.poll() is None:
            self.remaining()
            try:
                data = data[os.write(self.master, data):]
            except BlockingIOError:
                self.pump(0.01)
        return not data

    def expect_result(self, status, code):
        while self.process.poll() is None:
            self.pump(0.02)
        while self.read(0):
            self.remaining()
        self.require(self.process.returncode == code, f"Expected exit code {code}")
        try:
            result = json.loads(self.stdout)
        except (ValueError, UnicodeError) as exc:
            self.require(False, f"Invalid stdout JSON: {exc}")
        self.require(
            isinstance(result, dict) and result.get("status") == status,
            f"Expected JSON status {status!r}",
        )
        return result

    def expect_move_frame(self, line, target=TARGET):
        try:
            frame = json.loads(line)
        except (ValueError, UnicodeError) as exc:
            self.require(False, f"Invalid serial JSON: {exc}")
        expected = {**MOVE_FRAME, "X": target[0], "Y": target[1]}
        self.require(frame == expected, f"Expected serial command {expected}")

    def await_motion_frame(self, queued_samples=b"", target=TARGET):
        # The startup input clear can discard the first sample. Keep feeding the
        # same baseline until the CLI has had a chance to select it and move.
        while b"\n" not in self.wire and self.process.poll() is None:
            self.send(sample(START) + queued_samples)
            self.pump(0.03)
        self.read(0)  # Track may have exited before pump read its command.
        self.require(b"\n" in self.wire, "CLI did not send a motion command")
        self.expect_move_frame(self.wire.split(b"\n", 1)[0], target)

    def await_move(self, queued_samples=b""):
        self.await_motion_frame(queued_samples)
        # The CLI clears input again immediately after sending T=133.
        self.pump(0.05)

    def expect_single_move(self, target=TARGET):
        lines = self.wire.split(b"\n")
        self.require(len(lines) == 2 and not lines[1], "Expected exactly one serial line")
        self.expect_move_frame(lines[0], target)


@contextmanager
def cli(binary, args):
    with ExitStack() as cleanup:
        master, slave = pty.openpty()
        cleanup.callback(os.close, master)
        # Keep the slave open until after draining the master, even if the CLI exits.
        cleanup.callback(os.close, slave)
        tty.setraw(slave)
        process = subprocess.Popen(
            [binary, "--port", os.ttyname(slave), "--timeout-ms", str(TIMEOUT_MS), *args],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        cleanup.callback(process.stdout.close)
        cleanup.callback(process.stderr.close)
        try:
            yield Peer(master, process)
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=1)


def fragmented_read_only_status(binary):
    with cli(binary, ["status"]) as peer:
        frame = sample((1.25, -2.5))
        split = len(frame) // 2
        # Retry full split frames in case startup discarded some of the bytes.
        while peer.process.poll() is None:
            peer.send(frame[:split])
            peer.pump(0.03)
            peer.send(frame[split:])
            peer.pump(0.03)
        peer.expect_result("ok", 0)
        peer.require(not peer.wire, "Read-only status wrote to the serial port")


def single_axis_miss_times_out(binary):
    with cli(binary, motion_args(TARGET)) as peer:
        peer.await_move()
        sent = 0
        while peer.process.poll() is None:
            if peer.send(sample(PAN_ONLY)):
                sent += 1
            peer.pump(0.03)
        peer.expect_result("timeout", 2)
        peer.require(sent >= 3, "CLI exited before three one-axis samples were sent")
        peer.expect_single_move()


def arrives_on_third_match(binary):
    with cli(binary, motion_args(TARGET)) as peer:
        peer.await_move()
        for count in (1, 2):
            peer.require(peer.send(sample(TARGET)), "CLI stopped accepting feedback")
            peer.pump(0.12)
            peer.require(peer.process.poll() is None, f"CLI exited after only {count} matches")
        peer.require(peer.send(sample(TARGET)), "CLI exited before the third match")
        # No more feedback: the CLI must finish using these three samples.
        peer.expect_result("arrived", 0)
        peer.expect_single_move()


def queued_target_samples_do_not_complete_move(binary):
    with cli(binary, motion_args(TARGET)) as peer:
        peer.await_move(sample(TARGET) * 3)
        peer.expect_result("timeout", 2)
        peer.expect_single_move()


def rejects_out_of_range(binary):
    with cli(binary, motion_args((21, 0))) as peer:
        while peer.process.poll() is None:
            peer.send(sample(START))
            peer.pump(0.03)
        peer.expect_result("rejected", 3)
        peer.require(not peer.wire, "Out-of-range target wrote to the serial port")


def track_sends_without_waiting_for_arrival(binary):
    with cli(binary, motion_args(TARGET, "track")) as peer:
        peer.await_motion_frame()
        # No arrival samples. Track must finish well before an arrival timeout.
        peer.pump((TIMEOUT_MS / 1000) / 2)
        peer.require(peer.process.poll() is not None, "Track waited after sending")
        result = peer.expect_result("sent", 0)
        peer.require(
            result.get("actual") == {"pan": START[0], "tilt": START[1]},
            "Track did not report the pre-write sample",
        )
        peer.require(
            result.get("target") == {"pan": TARGET[0], "tilt": TARGET[1]},
            "Track did not report the commanded target",
        )
        peer.expect_single_move()


def track_rejects_invalid_motion_without_writing(binary):
    for target, start, reason in (
        ((21, 0), START, "target_outside_limits"),
        (TARGET, (21, 0), "start_outside_limits"),
        (TARGET, (-3, 0), "step_exceeds_limit"),
    ):
        with cli(binary, motion_args(target, "track")) as peer:
            while peer.process.poll() is None:
                peer.send(sample(start))
                peer.pump(0.03)
            result = peer.expect_result("rejected", 3)
            peer.require(result.get("reason") == reason, f"Expected rejection: {reason}")
            peer.require(not peer.wire, "Rejected track wrote to the serial port")


def track_times_out_without_feedback_and_does_not_write(binary):
    with cli(binary, motion_args(TARGET, "track")) as peer:
        result = peer.expect_result("timeout", 2)
        peer.require(result.get("reason") == "no_initial_feedback", "Wrong timeout reason")
        peer.require(not peer.wire, "Track without feedback wrote to the serial port")


def track_can_replace_a_previous_goal_at_current_position(binary):
    target = (0.05, -0.05)
    with cli(binary, motion_args(target, "track")) as peer:
        peer.await_motion_frame(target=target)
        peer.expect_result("sent", 0)
        peer.expect_single_move(target)


def aim_matches_the_factory_joystick_without_feedback(binary):
    args = ["aim", "--pan=6.5", "--tilt=-4.25", "--pan-range=-20:20", "--tilt-range=-20:20"]
    with cli(binary, args) as peer:
        result = peer.expect_result("sent", 0)
        peer.require(result.get("actual") is None, "Aim must not wait for feedback")
        frames = [json.loads(line) for line in peer.wire.splitlines()]
        expected = {"T": 133, "X": 6.5, "Y": -4.25, "SPD": 0, "ACC": 128}
        peer.require(frames == [expected], f"Expected exactly one {expected} serial frame")


def directional_move_and_stop_use_factory_frames(binary):
    args = ["jog", "--pan=20", "--tilt=5", "--pan-range=-20:20",
            "--tilt-range=-20:20", "--jog-speed=60"]
    with cli(binary, args) as peer:
        peer.expect_result("sent", 0)
        expected = {"T": 134, "X": 20, "Y": 5, "SX": 60, "SY": 60}
        peer.require([json.loads(line) for line in peer.wire.splitlines()] == [expected],
                     f"Expected exactly one {expected} serial frame")
    with cli(binary, ["stop"]) as peer:
        peer.expect_result("stopped", 0)
        peer.require([json.loads(line) for line in peer.wire.splitlines()] == [{"T": 135}],
                     "Expected exactly one stop frame")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", help="path to the built catfriend-gimbal executable")
    binary = str(Path(parser.parse_args().binary).resolve())
    for case in (
        fragmented_read_only_status,
        single_axis_miss_times_out,
        arrives_on_third_match,
        queued_target_samples_do_not_complete_move,
        rejects_out_of_range,
        track_sends_without_waiting_for_arrival,
        track_rejects_invalid_motion_without_writing,
        track_times_out_without_feedback_and_does_not_write,
        track_can_replace_a_previous_goal_at_current_position,
        aim_matches_the_factory_joystick_without_feedback,
        directional_move_and_stop_use_factory_frames,
    ):
        try:
            case(binary)
        except (AssertionError, OSError, subprocess.TimeoutExpired) as exc:
            parser.exit(1, f"FAIL {case.__name__}: {exc}\n")
        print(f"PASS {case.__name__}")


if __name__ == "__main__":
    main()