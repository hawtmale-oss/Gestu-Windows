import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./evaluate-harness.mjs', import.meta.url))
const run = (...args) => spawnSync(process.execPath, [script, ...args], { windowsHide:true, encoding:'utf8' })
const {suite, cases} = JSON.parse(run('cases').stdout)
const fixture = {suite, harness:'test-only', model:'fixture', timing:'synthetic',
  rows:cases.map(([id]) => ({id, pass:true, ms:1, extraTurns:0, usd:0}))}

test('gate detects regressions, missing cases and incompatible reports', t => {
  const dir = mkdtempSync(join(tmpdir(), 'gestu-eval-'))
  t.after(() => rmSync(dir, {recursive:true, force:true}))
  const baseline = join(dir,'baseline.json')
  const candidate = join(dir,'candidate.json')
  writeFileSync(baseline, JSON.stringify(fixture))
  const compare = data => {
    writeFileSync(candidate, JSON.stringify(data))
    return run('compare', baseline, candidate)
  }
  assert.equal(compare(fixture).status, 0)
  const failed = structuredClone(fixture)
  failed.rows.find(r => r.id === 'duplicate').pass = false
  const result = compare(failed)
  assert.equal(result.status, 1)
  assert.match(result.stdout, /"regressions":\["duplicate"\]/)
  for (const change of [{model:'other'}, {timing:'other'}, {rows:[]}, {suite:'other'}]) {
    assert.notEqual(compare({...fixture,...change}).status, 0)
  }
  const invalid = structuredClone(fixture)
  invalid.rows[0].usd = -1
  assert.notEqual(compare(invalid).status, 0)
  assert.notEqual(run('replay','nonexistent').status, 0)
})
