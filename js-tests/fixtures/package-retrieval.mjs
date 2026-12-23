// Drives the production binary, with its real adapters, against a synthetic IMAP server.
import { execFile, execFileSync } from 'node:child_process';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createServer } from 'node:tls';
import { promisify } from 'node:util';
import assert from 'node:assert/strict';
import { runInTerminal } from './terminal.mjs';

export async function checkRetrieval({ executable, consumer, temporary, config }) {
  const certPath = join(temporary, 'cert.pem'), keyPath = join(temporary, 'key.pem');
  const openssl = join(temporary, 'openssl.cnf');
  await writeFile(openssl, '[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=localhost\n[ext]\nsubjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=critical,CA:TRUE\n');
  execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-config', openssl,
    '-keyout', keyPath, '-out', certPath], { stdio: 'ignore', timeout: 15000 });
  const commands = [], sockets = new Set();
  const flags = new Set(['\\Flagged']);
  let uidValidity = 99;
  let messageExists = true;
  let moveFolders = '';
  let loseMoveAck = false;
  let includeMapping = true;
  let pauseAck;
  let messageFolder = 'INBOX';
  let movedUid = 2;
  let capabilities = 'IMAP4rev1 AUTH=PLAIN NAMESPACE';
  const body = Buffer.from('A synthetic report: delivery is Friday.');
  const server = createServer({ key: await readFile(keyPath), cert: await readFile(certPath) }, socket => {
    sockets.add(socket);
    socket.on('error', () => {});
    socket.on('close', () => sockets.delete(socket));
    let pending = '', auth, selected;
    socket.on('data', chunk => {
      pending += chunk.toString();
      for (;;) {
        const end = pending.indexOf('\r\n');
        if (end < 0) break;
        const line = pending.slice(0, end); pending = pending.slice(end + 2);
        if (auth) {
          const valid = Buffer.from(line, 'base64').toString() === '\0work@example.com\0synthetic-package-password';
          socket.write(`${auth} ${valid ? 'OK' : 'NO'} authentication\r\n`); auth = undefined; continue;
        }
        const [tag, verb, ...args] = line.split(' ');
        const command = [verb, ...args].join(' ');
        commands.push(command);
        if (verb === 'CAPABILITY') socket.write(`* CAPABILITY ${capabilities}\r\n${tag} OK capabilities\r\n`);
        else if (command === 'AUTHENTICATE PLAIN') { auth = tag; socket.write('+ \r\n'); }
        else if (verb === 'NAMESPACE') socket.write(`* NAMESPACE (("" "/")) NIL NIL\r\n${tag} OK namespace\r\n`);
        else if (verb === 'LIST') socket.write(`* LIST () "/" "INBOX"\r\n${moveFolders}${tag} OK listed\r\n`);
        else if (verb === 'LSUB') socket.write(`${tag} OK subscribed\r\n`);
        else if (verb === 'EXAMINE') socket.write(`* 2 EXISTS\r\n* FLAGS (\\Seen)\r\n* OK [UIDVALIDITY 99] valid\r\n* OK [UIDNEXT 3] next\r\n${tag} OK [READ-ONLY] opened\r\n`);
        else if (verb === 'SELECT') {
          selected = args[0].replaceAll('"', '');
          socket.write(`* 2 EXISTS\r\n* FLAGS (\\Seen \\Flagged)\r\n* OK [UIDVALIDITY ${uidValidity}] valid\r\n${tag} OK [READ-WRITE] opened\r\n`);
        } else if (command.startsWith('UID MOVE ')) {
          assert.equal(selected, messageFolder);
          const uid = Number(args[1]);
          assert.equal(uid, movedUid);
          messageFolder = args[2].replaceAll('"', '');
          movedUid++;
          const mapping = includeMapping ? `* OK [COPYUID ${uidValidity} ${uid} ${movedUid}] moved\r\n` : '';
          const acknowledge = () => socket.write(`${mapping}${tag} OK moved\r\n`);
          if (loseMoveAck) socket.destroy();
          else if (pauseAck) pauseAck(acknowledge);
          else acknowledge();
        }
        else if (/^UID STORE 2 [+-]FLAGS\.SILENT \(\\Seen\)$/.test(command)) {
          if (messageExists) {
            if (command.includes('+FLAGS')) flags.add('\\Seen');
            else flags.delete('\\Seen');
          }
          socket.write(`${tag} OK stored\r\n`);
        } else if (command.startsWith('UID SEARCH')) {
          const range = command.match(/UID (\d+):(\d+)/);
          const uids = range ? [1, 2].filter(uid => uid >= Number(range[1]) && uid <= Number(range[2])) : [];
          socket.write(`* SEARCH ${uids.join(' ')}\r\n${tag} OK searched\r\n`);
        } else if (command.startsWith('UID FETCH')) {
          const uid = Number(args[1]);
          const partial = command.match(/BODY\.PEEK\[1\]<(\d+)\.(\d+)>/);
          if (/^UID FETCH \d+ \(?UID\)?$/i.test(command)) {
            if (messageExists && selected === messageFolder && uid === movedUid) socket.write(`* 1 FETCH (UID ${uid})\r\n`);
            socket.write(`${tag} OK fetched\r\n`);
            continue;
          }
          // Searches request several UIDs at once; answer each existing one in mailbox order.
          const uids = messageExists ? [1, 2].filter(value => args[1].split(',').map(Number).includes(value)) : [];
          for (const uid of uids) {
            if (command.includes('FLAGS') && !command.includes('ENVELOPE')) {
              socket.write(`* ${uid} FETCH (UID ${uid} FLAGS (${[...flags].join(' ')}))\r\n`);
            } else if (partial) {
              const offset = Number(partial[1]), bytes = body.subarray(offset, offset + Number(partial[2]));
              socket.write(`* ${uid} FETCH (UID ${uid} BODY[1]<${offset}> {${bytes.length}}\r\n`);
              socket.write(bytes); socket.write(')\r\n');
            } else {
              const headers = 'References: <prior@example.com>\r\n\r\n';
              const envelope = `("Sun, 15 Nov 2026 00:00:00 +0000" "Report ${uid}" ((NIL NIL "sender" "example.com")) NIL NIL ((NIL NIL "work" "example.com")) NIL NIL NIL "<report-${uid}@example.com>")`;
              socket.write(`* ${uid} FETCH (UID ${uid} FLAGS () INTERNALDATE "15-Nov-2026 00:00:00 +0000" ENVELOPE ${envelope} BODYSTRUCTURE ("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" ${body.length} 1) BODY[HEADER.FIELDS (REFERENCES)] {${Buffer.byteLength(headers)}}\r\n${headers})\r\n`);
            }
          }
          socket.write(`${tag} OK fetched\r\n`);
        } else socket.write(`${tag} BAD unexpected\r\n`);
      }
    });
    socket.write(`* OK [CAPABILITY ${capabilities}] synthetic mailbox\r\n`);
  });
  server.on('tlsClientError', () => {});
  try {
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const account = { id: 'work', email: 'work@example.com', capabilities: ['read'], retrieval: {
      backend: 'imap', imap: { host: '127.0.0.1', port: server.address().port, secure: true },
      auth: { kind: 'password', secretRef: { kind: 'env', name: 'DISPATCH_PACK_PASSWORD' } },
    } };
    const before = JSON.stringify({ version: 2, accounts: [account] });
    await writeFile(join(config, 'config.json'), before);
    const env = { PATH: process.env.PATH, HOME: join(temporary, 'home'),
      DISPATCH_CONFIG_DIR: config, NODE_EXTRA_CA_CERTS: certPath, DISPATCH_PACK_PASSWORD: 'synthetic-package-password' };
    const run = async args => {
      const { stdout, stderr } = await promisify(execFile)(executable, [...args, '--json'], { cwd: consumer, timeout: 10000, env });
      assert.equal(stderr, '');
      assert.equal(stdout.trim().split('\n').length, 1);
      const result = JSON.parse(stdout);
      assert.equal(result.ok, true, stdout);
      assert.equal(result.meta.partial, false, stdout);
      assert.doesNotMatch(stdout, /synthetic-package-password/);
      return result.data;
    };
    assert.equal((await run(['folder', 'list', '--account', 'work']))[0].path, 'INBOX');
    const first = await run(['message', 'search', '--account', 'work', '--folder', 'INBOX', '--subject', 'report', '--unread', '--limit', '1', '--preview-bytes', '8']);
    assert.equal(first.messages.length, 1);
    assert.equal(first.messages[0].subject, 'Report 2');
    assert.equal(first.messages[0].preview.bytes, 8);
    assert.equal(first.hasMore, true);
    const second = await run(['message', 'search', '--account', 'work', '--cursor', first.nextCursor, '--limit', '1']);
    assert.equal(second.messages[0].subject, 'Report 1');
    assert.equal(second.hasMore, false);
    const message = await run(['message', 'get', '--account', 'work', '--id', first.messages[0].id, '--body', 'text', '--max-bytes', '16']);
    assert.equal(message.message.id, first.messages[0].id);
    assert.equal(message.body.content, body.subarray(0, 16).toString());
    assert.equal(message.body.bytes, 16);
    assert.equal(message.body.truncated, true);
    const metadata = await run(['message', 'get', '--account', 'work', '--id', message.message.id, '--body', 'none']);
    assert.equal(metadata.body, null);
    assert.deepEqual(metadata.message.flags, []);
    assert.equal(await readFile(join(config, 'config.json'), 'utf8'), before);
    assert(commands.every(command => /^(CAPABILITY|AUTHENTICATE|NAMESPACE|LIST|LSUB|EXAMINE|UID SEARCH|UID FETCH)\b/.test(command)), JSON.stringify(commands));
    const fetches = commands.filter(command => command.startsWith('UID FETCH'));
    assert(fetches.every(command => command.includes('BODY.PEEK[') && !command.includes('BODY.PEEK[]')));
    const bodies = fetches.filter(command => command.includes('BODY.PEEK[1]'));
    assert(bodies.length > 0);
    assert(bodies.every(command => /BODY\.PEEK\[1\]<0\.\d+>/.test(command)));
    const mark = name => run(['message', name, '--account', 'work', '--id', message.message.id]);
    const failsWith = code => error => JSON.parse(error.stdout).error.code === code;
    await assert.rejects(mark('mark-read'), failsWith('CAPABILITY_DISABLED'));
    const enable = async flag => {
      const args = ['account', 'update', '--account', 'work', flag];
      await assert.rejects(run(args), failsWith('INTERACTIVE_REQUIRED'));
      const { status, output } = await runInTerminal({ command: [executable, ...args], env });
      assert.equal(status, 0, output);
    };
    await enable('--enable-read-status');
    for (const name of ['mark-read', 'mark-read', 'mark-unread', 'mark-unread']) {
      const read = name === 'mark-read';
      assert.deepEqual(await mark(name), { account: 'work', id: message.message.id, read });
      assert.deepEqual([...flags], read ? ['\\Flagged', '\\Seen'] : ['\\Flagged']);
    }
    messageExists = false;
    await assert.rejects(mark('mark-read'), failsWith('MESSAGE_NOT_FOUND'));
    messageExists = true;
    uidValidity++;
    const stores = commands.filter(command => command.startsWith('UID STORE')).length;
    await assert.rejects(mark('mark-read'), failsWith('STALE_REFERENCE'));
    assert.equal(commands.filter(command => command.startsWith('UID STORE')).length, stores);
    await run(['account', 'update', '--account', 'work', '--disable-read-status']);
    await assert.rejects(mark('mark-unread'), failsWith('CAPABILITY_DISABLED'));
    const move = (name, id, requestId) => run(['message', name, '--account', 'work', '--id', id, '--request-id', requestId]);
    const source = message.message.id;
    await assert.rejects(move('archive', source, 'first'), failsWith('CAPABILITY_DISABLED'));
    await enable('--enable-moves');
    await assert.rejects(move('archive', source, 'first'), failsWith('MOVE_UNSUPPORTED'));
    capabilities += ' MOVE UIDPLUS SPECIAL-USE';
    await assert.rejects(move('archive', source, 'first'), failsWith('MAILBOX_NOT_FOUND'));
    const archive = '* LIST (\\Archive) "/" "Records"\r\n';
    moveFolders = archive + '* LIST (\\Archive) "/" "Duplicate"\r\n';
    await assert.rejects(move('archive', source, 'first'), failsWith('DESTINATION_AMBIGUOUS'));
    moveFolders = archive + '* LIST (\\Trash) "/" "Bin"\r\n';
    await assert.rejects(move('archive', source, 'first'), failsWith('STALE_REFERENCE'));
    uidValidity = 99;
    const ackPaused = new Promise(resolve => { pauseAck = resolve; });
    const pendingMove = move('archive', source, 'first');
    const acknowledge = await Promise.race([ackPaused, pendingMove.then(() => assert.fail('Expected pending acknowledgment'))]);
    try {
      await assert.rejects(move('archive', source, 'first'), failsWith('REQUEST_IN_PROGRESS'));
    } finally { pauseAck = undefined; acknowledge(); }
    const receipt = await pendingMove;
    assert.equal(receipt.folder, 'Records');
    assert(receipt.destinationId);
    assert.deepEqual(await move('archive', source, 'first'), receipt);
    await assert.rejects(move('trash', source, 'first'), failsWith('REQUEST_ID_CONFLICT'));
    await assert.rejects(move('trash', source, 'missing'), failsWith('MESSAGE_NOT_FOUND'));
    const same = await move('archive', receipt.destinationId, 'already-archived');
    assert.equal(same.destinationId, receipt.destinationId);
    const trashed = await move('trash', receipt.destinationId, 'second');
    assert.equal(trashed.folder, 'Bin');
    assert.equal(messageFolder, 'Bin');
    includeMapping = false;
    const noMapping = await move('archive', trashed.destinationId, 'no-map');
    assert.equal(noMapping.folder, 'Records');
    assert.equal(noMapping.destinationId, null);
    assert.deepEqual(await move('archive', trashed.destinationId, 'no-map'), noMapping);
    // Use a separate synthetic inbox message to exercise a dropped acknowledgment.
    messageFolder = 'INBOX';
    movedUid = 1;
    loseMoveAck = true;
    await assert.rejects(move('archive', second.messages[0].id, 'lost'), failsWith('MOVE_UNKNOWN'));
    await assert.rejects(move('archive', second.messages[0].id, 'lost'), failsWith('MOVE_UNKNOWN'));
    assert.equal(commands.filter(cmd => cmd.startsWith('UID MOVE')).length, 4);
    assert(!commands.some(cmd => /EXPUNGE|UID COPY|\\Deleted/i.test(cmd)));
    await run(['account', 'update', '--account', 'work', '--disable-moves']);
    await assert.rejects(move('trash', source, 'disabled'), failsWith('CAPABILITY_DISABLED'));
    // A renamed account reaches the same mailbox and keeps its move history.
    await enable('--enable-moves');
    loseMoveAck = false;
    messageFolder = 'INBOX';
    movedUid = 1;
    const rename = async (from, to) => {
      const args = ['account', 'rename', '--account', from, '--to', to];
      await assert.rejects(run(args), failsWith('INTERACTIVE_REQUIRED'));
      const { status, output } = await runInTerminal({ command: [executable, ...args], env });
      assert.equal(status, 0, output);
    };
    const office = (name, id, requestId) => run(['message', name, '--account', 'office', '--id', id, '--request-id', requestId]);
    await rename('work', 'office');
    await assert.rejects(run(['folder', 'list', '--account', 'work']), failsWith('ACCOUNT_NOT_CONFIGURED'));
    const found = (await run(['message', 'search', '--account', 'office', '--folder', 'INBOX', '--subject', 'report'])).messages;
    const again = found.find(entry => entry.subject === 'Report 1').id;
    await assert.rejects(office('archive', second.messages[0].id, 'lost'), failsWith('INVALID_REFERENCE'));
    await assert.rejects(office('archive', again, 'lost'), failsWith('REQUEST_ID_CONFLICT'));
    assert.equal(commands.filter(cmd => cmd.startsWith('UID MOVE')).length, 4);
    const moved = await office('archive', again, 'after-rename');
    assert.equal(moved.account, 'office');
    assert.equal(moved.folder, 'Records');
    assert.deepEqual(await office('archive', again, 'after-rename'), moved);
    assert.equal(commands.filter(cmd => cmd.startsWith('UID MOVE')).length, 5);
    await rename('office', 'work');
    await assert.rejects(move('archive', second.messages[0].id, 'lost'), failsWith('MOVE_UNKNOWN'));
    assert.deepEqual(await move('archive', source, 'first'), receipt);
  } finally {
    for (const socket of sockets) socket.destroy();
    await new Promise(resolve => server.close(resolve));
  }
}
