import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const ROOT = new URL('../', import.meta.url);
const CANONICAL_APACHE_2_SHA256 =
  'c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4';
const CANONICAL_APACHE_2_PRE_END_SHA256 =
  '09ae9bf1886f530f7338889ef805f37b288ec6adedd1e1e32058921acf05a782';
const END_OF_TERMS = 'END OF TERMS AND CONDITIONS';
const APPENDIX_HEADER = 'APPENDIX: How to apply the Apache License to your work.';

const sha256 = text => createHash('sha256').update(text, 'utf8').digest('hex');

test('LICENSE matches the canonical Apache-2.0 text byte for byte', () => {
  const license = readFileSync(new URL('LICENSE', ROOT), 'utf8');

  assert.ok(!license.includes('\r'), 'LICENSE must use LF line endings');
  assert.ok(license.includes(END_OF_TERMS), 'LICENSE must include END OF TERMS AND CONDITIONS');
  assert.ok(license.includes(APPENDIX_HEADER), 'LICENSE must include the canonical APPENDIX');

  const endIdx = license.indexOf(END_OF_TERMS);
  const normalizedPreEnd = license.slice(0, endIdx).replace(/\s+/g, ' ').trim();
  assert.equal(sha256(normalizedPreEnd), CANONICAL_APACHE_2_PRE_END_SHA256);
  assert.equal(sha256(license), CANONICAL_APACHE_2_SHA256);
});

test('NOTICE preserves the copyright notice at repo root', () => {
  const notice = readFileSync(new URL('NOTICE', ROOT), 'utf8');

  assert.ok(!notice.includes('\r'), 'NOTICE must use LF line endings');
  assert.ok(
    notice.includes('Copyright 2026 Johnny IV Young Ospino'),
    'NOTICE must include the repository copyright line'
  );
});

test('package.json declares Apache-2.0 and ships LICENSE and NOTICE', () => {
  const pkg = JSON.parse(readFileSync(new URL('package.json', ROOT), 'utf8'));

  assert.equal(pkg.license, 'Apache-2.0');
  assert.ok(Array.isArray(pkg.files), 'package.json must declare a files allowlist');
  assert.ok(pkg.files.includes('LICENSE'), 'package.json files must include LICENSE');
  assert.ok(pkg.files.includes('NOTICE'), 'package.json files must include NOTICE');
});
