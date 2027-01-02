"""Load the Unica bridge with the DSH 0.3 public tool factory and no private exports."""

import json
import subprocess
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


class DshToolTests(unittest.TestCase):
    def test_manifest_pins_the_target_mcp_client(self):
        manifest = json.loads((ROOT / "plugins/unica/package.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["dependencies"]["@deepseek-ai/dsh-mcp-client"], "0.3.0-rc.2")

    def test_registration_and_reconnect_budget(self):
        script = """
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';

// Keep CI offline and run the real supervisor without waiting out the backoff.
const modules = new Map([
  ['@deepseek-ai/dsh-mcp-client', `
    export function createMcpToolDefinition(ctx, options) { return options; }
  `],
  ['@modelcontextprotocol/client/stdio', 'export class StdioClientTransport { close() {} }'],
  ['@modelcontextprotocol/client', `
    export class Client {
      static attempts = 0;
      static mode = 'online';
      connect() {
        Client.attempts++;
        if (Client.mode === 'offline') throw new Error('offline');
      }
      getServerCapabilities() {
        return Client.mode === 'unsupported' ? {} : { experimental: { 'pro.ingvar/unica-dsh-workspace': {} } };
      }
      listTools() { return { tools: [{ name: 'unica.view' }, { name: 'check' }] }; }
      getInstructions() { return ''; }
      close() { this.onclose(); }
    }
  `],
  ['node:timers/promises', `
    export const delays = [];
    export async function setTimeout(ms) { delays.push(ms); }
  `],
]);
registerHooks({
  resolve(name, context, next) {
    if (!modules.has(name)) return next(name, context);
    return { shortCircuit: true, url: 'data:text/javascript,' + encodeURIComponent(modules.get(name)) };
  },
});

const { Client } = await import('@modelcontextprotocol/client');
const { delays } = await import('node:timers/promises');
const { apply } = await import('./plugins/unica/dsh/tools.mjs');
const registrations = [];
const removals = [];
let dispose;
const ctx = {
  on() {}, inject() {}, effect(fn) { dispose = fn(); },
  logger: { warn() {} },
  tools: {
    register(tool) {
      registrations.push([tool.name, tool.rawName]);
      return () => removals.push(tool.name);
    },
  },
};

await apply(ctx);
assert.deepEqual(registrations, [
  ['mcp__unica__unica_view_6f3a42290cc8', 'unica.view'],
  ['mcp__unica__check', 'check'],
]);

await dispose();
assert.deepEqual(removals, registrations.map(([name]) => name));
assert.deepEqual(delays, []);

async function checkFailure(mode, expectedDelays) {
  Client.mode = mode;
  Client.attempts = 0;
  delays.length = 0;

  await apply(ctx);
  // Let all immediately resolved delays finish before shutting down the bridge.
  await new Promise(setImmediate);
  await dispose();

  assert.equal(Client.attempts, 1 + expectedDelays.length);
  assert.deepEqual(delays, expectedDelays);
}

await checkFailure('unsupported', []);
await checkFailure('offline', [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000, 30000]);
"""
        subprocess.run(
            ["node", "--input-type=module", "--eval", script], cwd=ROOT, check=True, timeout=10,
        )
