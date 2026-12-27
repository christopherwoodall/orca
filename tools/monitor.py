#!/usr/bin/env python3
"""Raw serial console for the ORCA device (make monitor)."""
import sys
import time

import serial


def main() -> None:
    port = sys.argv[1] if len(sys.argv) > 1 else "/dev/cu.usbmodem5D330676991"
    s = serial.Serial(port, 115200, timeout=0.5)
    # Pulse reset via the bridge's RTS line so we see the boot banner too.
    s.dtr = False
    s.rts = True
    time.sleep(0.1)
    s.rts = False
    try:
        while True:
            chunk = s.read(4096)
            if chunk:
                sys.stdout.write(chunk.decode("utf-8", "replace"))
                sys.stdout.flush()
    except KeyboardInterrupt:
        pass
    finally:
        s.close()


if __name__ == "__main__":
    main()
