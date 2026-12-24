import { describe, it, expect, vi, afterEach } from 'vitest';
import { createRequire } from 'module';

const require = createRequire(import.meta.url);

describe('ws ping interval cleanup', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.resetModules();
  });

  it('clears the ping interval when the http server closes', () => {
    vi.useFakeTimers();
    process.env.PORT = '0';
    const mod = require('../src/server.js');
    expect(vi.getTimerCount()).toBeGreaterThanOrEqual(1);
    mod.server.emit('close');
    expect(vi.getTimerCount()).toBe(0);
    mod.server.close();
  });
});
