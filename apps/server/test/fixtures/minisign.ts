import { createHash, createPublicKey, generateKeyPairSync, randomBytes, sign, verify, type KeyObject } from 'node:crypto';

/**
 * A throwaway minisign key for tests: signs like `minisign -S` (Ed25519 over the BLAKE2b-512
 * of the file, plus the global signature over the trusted comment), so release folders made
 * by the tests verify with `minisign -V`, `minisign-verify` (Rust) and install.sh.
 */
export function minisignKey(): { publicKey: string; sign: (data: Buffer, trusted?: string) => string } {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const raw = Buffer.from(publicKey.export({ format: 'jwk' }).x!, 'base64url');
  const keyId = randomBytes(8);
  return {
    publicKey: Buffer.concat([Buffer.from('Ed'), keyId, raw]).toString('base64'),
    sign: (data, trusted = 'timestamp:0') => signWith(privateKey, keyId, data, trusted),
  };
}

function signWith(key: KeyObject, keyId: Buffer, data: Buffer, trusted: string): string {
  const sig = sign(null, createHash('blake2b512').update(data).digest(), key);
  const global = sign(null, Buffer.concat([sig, Buffer.from(trusted)]), key);
  return [
    'untrusted comment: signature from a test key',
    Buffer.concat([Buffer.from('ED'), keyId, sig]).toString('base64'),
    `trusted comment: ${trusted}`,
    global.toString('base64'),
    '',
  ].join('\n');
}

/** Check a minisign signature like `minisign -V` (prehashed signatures only). */
export function minisignVerify(publicKey: string, data: Buffer, signature: string): boolean {
  const pk = Buffer.from(publicKey, 'base64');
  const lines = signature.split('\n');
  const sig = Buffer.from(lines[1] ?? '', 'base64');
  const trusted = (lines[2] ?? '').replace(/^trusted comment: /, '');
  const global = Buffer.from(lines[3] ?? '', 'base64');
  if (pk.length !== 42 || sig.length !== 74 || sig.subarray(0, 2).toString() !== 'ED' || !sig.subarray(2, 10).equals(pk.subarray(2, 10))) return false;
  const key = createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: pk.subarray(10).toString('base64url') }, format: 'jwk' });
  const bare = sig.subarray(10);
  return verify(null, createHash('blake2b512').update(data).digest(), key, bare) && verify(null, Buffer.concat([bare, Buffer.from(trusted)]), key, global);
}
