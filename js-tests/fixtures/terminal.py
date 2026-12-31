"""Real POSIX terminal driver; synthetic test inputs arrive over private stdin."""
import errno
import json
import os
import pty
import select
import signal
import subprocess
import sys
import termios
import time


def settings(descriptor):
    """Terminal settings without PENDIN, which macOS sets itself on return to line mode, until the next read."""
    values = termios.tcgetattr(descriptor)
    if sys.platform == 'darwin':
        values[3] &= ~termios.PENDIN
    return values


request = json.load(sys.stdin)
controller, terminal = pty.openpty()
before = settings(terminal)
child = subprocess.Popen(request['command'], stdin=terminal, stdout=terminal, stderr=terminal, env=request['env'])
transcript = b''
steps = iter(request.get('steps', []))
step = next(steps, None)
position = 0
deadline = time.monotonic() + 15
try:
    while True:
        if time.monotonic() > deadline:
            raise RuntimeError('Terminal command did not finish')
        ready, _, _ = select.select([controller], [], [], 0.05)
        if ready:
            try:
                chunk = os.read(controller, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            transcript += chunk
        if step and step['expect'].encode() in transcript[position:]:
            position = len(transcript)
            if 'delay' in step:
                time.sleep(step['delay'])
            if 'signal' in step:
                child.send_signal(getattr(signal, step['signal']))
            else:
                os.write(controller, step['send'].encode())
            step = next(steps, None)
        if child.poll() is not None and not ready:
            break
    status = child.wait(timeout=2)
    after = settings(terminal)
    print(json.dumps({'status': status, 'output': transcript.decode(errors='replace'),
                      'restored': before == after, 'stepsComplete': step is None}))
finally:
    if child.poll() is None:
        child.kill()
        child.wait()
    os.close(controller)
    os.close(terminal)
