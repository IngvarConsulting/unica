"""The DSH chat must receive the successful result of the Unica tool."""

import subprocess
import unittest
from pathlib import Path


class DshOutputTests(unittest.TestCase):
    def test_native_chat_renders_structured_success_and_preserves_existing_blocks(self):
        script = """
import assert from 'node:assert/strict';
import { withUnicaRenderer } from './plugins/unica/dsh/output.mjs';

const host = { schema: {}, render: (_args, value) => value.content };
const output = withUnicaRenderer(host);
const result = {
  structuredContent: { ok: true, data: { title: 'Валюты' }, next: [] },
  content: [],
};
const [block] = output.render({}, result);
assert.equal(block.type, 'text');
assert.deepEqual(JSON.parse(block.text), result.structuredContent);
assert.deepEqual(result.content, []);
assert.equal(output.schema, host.schema);

const body = [{ type: 'text', text: '{}' }, { type: 'text', text: 'Процедура Тест()' }];
assert.equal(output.render({}, { content: body }), body);
const diagnostic = [{ type: 'text', text: 'source_unreadable' }];
assert.equal(output.render({}, { ...result, content: diagnostic }), diagnostic);
"""
        subprocess.run(
            ["node", "--input-type=module", "--eval", script], check=True,
            cwd=Path(__file__).resolve().parents[2],
        )
