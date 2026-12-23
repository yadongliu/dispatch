// The Rust programs under test. Build them first: cargo build --bins --examples
import { fileURLToPath } from 'node:url';

const build = process.env.DISPATCH_BUILD ?? 'debug';
const path = name => fileURLToPath(new URL(`../../target/${build}/${name}`, import.meta.url));
export const executable = path('dispatch');
/** The same CLI with fake providers. */
export const fixture = path('examples/fixture');

export const encodeMessageReference = ({ account, folder, uidValidity, uid }) => Buffer.from(JSON.stringify(
  { version: 1, backend: 'imap', account, folder, uidValidity, kind: 'message', uid })).toString('base64url');
