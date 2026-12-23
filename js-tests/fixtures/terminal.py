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

request = json.load(sys.stdin)
master, slave = pty.openpty()
before = termios.tcgetattr(slave)
child = subprocess.Popen(request['command'], stdin=slave, stdout=slave, stderr=slave, env=request['env'])
transcript = b''
steps = iter(request.get('steps', []))
step = next(steps, None)
position = 0
deadline = time.monotonic() + 15
try:
    while True:
        if time.monotonic() > deadline:
            raise RuntimeError('Terminal command did not finish')
        ready, _, _ = select.select([master], [], [], 0.05)
        if ready:
            try:
                chunk = os.read(master, 65536)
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
                os.write(master, step['send'].encode())
            step = next(steps, None)
        if child.poll() is not None and not ready:
            break
    status = child.wait(timeout=2)
    after = termios.tcgetattr(slave)
    print(json.dumps({'status': status, 'output': transcript.decode(errors='replace'),
                      'restored': before == after, 'stepsComplete': step is None}))
finally:
    if child.poll() is None:
        child.kill()
        child.wait()
    os.close(master)
    os.close(slave)
