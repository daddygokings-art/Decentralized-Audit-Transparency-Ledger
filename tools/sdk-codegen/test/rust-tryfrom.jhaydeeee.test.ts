import { describe, expect, it } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';
import { extractIdlFromSource } from '../src/abi/extract';
import { generateRust } from '../src/generators/rust';

const FIXTURE = path.join(__dirname, 'fixtures', 'mini-contract.rs');
const idl = extractIdlFromSource(fs.readFileSync(FIXTURE, 'utf8'), { source: 'mini-contract.rs' }).idl;

describe('rust generator checked conversions', () => {
  it('emits TryFrom<i64> and TryFrom<u32> for error codes', () => {
    const errors = generateRust(idl).find((f) => f.path.endsWith('errors.rs'));
    expect(errors?.contents).toContain('impl TryFrom<i64> for ContractErrorCode');
    expect(errors?.contents).toContain('impl TryFrom<u32> for ContractErrorCode');
  });
});
