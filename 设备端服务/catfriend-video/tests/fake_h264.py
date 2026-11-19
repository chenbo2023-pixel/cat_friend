#!/usr/bin/env python3
"""Emit real H264 with FFmpeg to exercise the Pi pipe adapter without a camera."""
import argparse
import os

parser = argparse.ArgumentParser()
parser.add_argument("--width", default="1280")
parser.add_argument("--height", default="720")
parser.add_argument("--framerate", default="15")
parser.add_argument("--bitrate", default="1500000")
parser.add_argument("--intra", default="15")
args, _ = parser.parse_known_args()
os.execvp("ffmpeg", [
    "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "warning",
    "-re", "-f", "lavfi", "-i",
    f"testsrc2=size={args.width}x{args.height}:rate={args.framerate}",
    "-c:v", "libx264", "-threads", "2", "-preset", "ultrafast",
    "-tune", "zerolatency", "-profile:v", "baseline", "-bf", "0",
    "-g", args.intra, "-b:v", args.bitrate, "-f", "h264", "pipe:1",
])