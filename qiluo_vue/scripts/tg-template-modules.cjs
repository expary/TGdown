// Exercise the same TypeScript rules used by both Vue screens, including on Node 18.
const fs = require('node:fs')
const path = require('node:path')
const vm = require('node:vm')
const ts = require('typescript')

function compile(source) {
  return ts.transpileModule(source, {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
  }).outputText
}

function loadModule(name, imports = {}) {
  const filename = path.resolve(__dirname, '../src/views/Tg', name)
  const exports = {}
  const code = compile(fs.readFileSync(filename, 'utf8'))
  vm.runInNewContext(code, { exports, require: (id) => imports[id] }, { filename })
  return exports
}

const taskMode = loadModule('task-mode.ts')
const rules = loadModule('DownloadTemplates/rules.ts', { '../task-mode': taskMode })
module.exports = { compile, loadModule, taskMode, rules }
