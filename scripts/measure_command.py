"""Measure one whole command, including startup, on Linux or macOS."""

import os
import subprocess
import sys
import tempfile
import time


def run(program, *args):
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as messages:
        start = time.perf_counter()
        process = subprocess.Popen([program, *args], stdout=output, stderr=messages)
        _, status, usage = os.wait4(process.pid, 0)
        wall = time.perf_counter() - start
        process.returncode = os.waitstatus_to_exitcode(status)
        if process.returncode:
            messages.seek(0)
            sys.exit(f"{process.args} failed: {messages.read().decode()}")
        output.seek(0)
        text = output.read().decode()
    # Linux counts in KB, macOS in bytes.
    return text, {
        "wall_ms": wall * 1000,
        "cpu_ms": (usage.ru_utime + usage.ru_stime) * 1000,
        "peak_bytes": usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024),
    }
