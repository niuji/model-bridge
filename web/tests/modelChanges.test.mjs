import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import ts from 'typescript'

const source = readFileSync(new URL('../src/utils/modelChanges.ts', import.meta.url), 'utf8')
const { outputText } = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ES2022 } })
const { modelChanges } = await import(`data:text/javascript;base64,${Buffer.from(outputText).toString('base64')}`)

const local = { model_id: 'demo', model_name: 'Demo', context_length: null, max_output_tokens: 8192 }
const remote = { ...local, model_name: 'New', context_length: 128000, max_output_tokens: 4096 }

test('lists renames, blank fills and changed limits together, all unchecked', () => {
  assert.deepEqual(modelChanges(local, remote), [
    { model_id: 'demo', field: 'model_name', before: 'Demo', after: 'New', checked: false },
    { model_id: 'demo', field: 'context_length', before: null, after: 128000, checked: false },
    { model_id: 'demo', field: 'max_output_tokens', before: 8192, after: 4096, checked: false },
  ])
})

test('skips unchanged values and unavailable upstream limits', () => {
  assert.deepEqual(modelChanges(remote, { ...remote, context_length: null, max_output_tokens: undefined }), [])
  assert.deepEqual(modelChanges(remote, remote), [])
})

test('System One only compares the name', () => {
  assert.deepEqual(modelChanges(local, remote, true).map(change => change.field), ['model_name'])
})
