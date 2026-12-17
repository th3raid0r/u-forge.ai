// Fixture only. No input workspace: every run gets two new private directories.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { canonical, throughV3 } from '../releases.mjs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

const server = process.argv[2]
assert(server, 'Pass the path printed by make author-mcp (see README)')
const author = join(dirname(server), 'u-forge-author')
const root = mkdtempSync(join(tmpdir(), 'sine-nomine-trial-'))
const directory = join(root, 'package')
mkdirSync(directory)
const {source, target, trial} = throughV3(directory)

function call(world, command, args) {
  const argv = ['--workspace', join(root, world), command, JSON.stringify(args)]
  return JSON.parse(execFileSync(author, argv, {encoding: 'utf8'}))
}
function install(world, identity) {
  const status = call(world, 'init', {source: 'package', directory, target: identity})
  assert.deepEqual(status.package, identity)
  return status.revision
}
install('control', target)
const expected_revision = install('campaign', source)

// Re-enact only the handoff, never the overlapping opening snapshot. IDs are
// newly assigned here; *these* identities must then survive both upgrades.
const ids = new Map()
const components = Object.values(trial.handoff)
for (const {nodes} of components) {
  for (const {id, name, object_type, properties} of nodes) {
    assert(!ids.has(id))
    const {committed} = call('campaign', 'insert', {expected_revision, name, object_type, properties})
    assert(committed)
    ids.set(id, committed)
  }
}
const edges = components.flatMap(component => component.edges)
for (const edge of edges) {
  const key = {from: ids.get(edge.from), edge_type: edge.edge_type, to: ids.get(edge.to)}
  assert(key.from && key.to)
  assert.deepEqual(call('campaign', 'connect', {expected_revision, ...key}).committed, key)
}
assert.equal(new Set(ids.values()).size, 24)
assert.equal(edges.length, 48)
writeFileSync(join(root, 'ids.json'), canonical(Object.fromEntries(ids)))
console.log(root)
