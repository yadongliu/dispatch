import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

const driver = fileURLToPath(new URL('./terminal.py', import.meta.url));
/** Run a command on a real pseudo-terminal; returns its status and combined output. */
export function runInTerminal({ command, env, steps = [] }) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [driver], { stdio: ['pipe', 'pipe', 'pipe'] });
    let stdout = '', stderr = '';
    child.stdout.on('data', data => { stdout += data; }); child.stderr.on('data', data => { stderr += data; });
    child.on('error', reject);
    child.on('close', code => {
      try {
        if (code) throw new Error(stderr);
        const result = JSON.parse(stdout);
        assert.equal(result.restored, true, 'Terminal settings were not restored');
        assert.equal(result.stepsComplete, true, result.output);
        resolve(result);
      } catch (error) { reject(error); }
    });
    child.stdin.end(JSON.stringify({ command, steps, env }));
  });
}
