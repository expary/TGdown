const fs = require('node:fs')
const path = require('node:path')
const vm = require('node:vm')
const assert = require('node:assert/strict')
const vue = require('vue')
const { parse, compileScript } = require('vue/compiler-sfc')
const { compile, rules } = require('./tg-template-modules.cjs')
const profiles = [
  {
    id: '100000000000000001',
    name: 'API A',
    url: 'http://a.test/tgBot/importTgMessages',
    warehouse_id: 23,
    upload_key: '********',
    auto_share: false,
    auto_publish: false,
    categories: ['旅行'],
    target_ids: ['10'],
    main_photo_count: 0
  },
  {
    id: '100000000000000002',
    name: 'API B',
    url: 'http://b.test/tgBot/importTgMessages',
    warehouse_id: 45,
    upload_key: '********',
    auto_share: false,
    auto_publish: false,
    categories: [],
    target_ids: [],
    main_photo_count: 0
  }
]
const clone = (value) => JSON.parse(JSON.stringify(value))
const saves = []
const api = {
  getVaultDashApis: async () => ({ data: { list: clone(profiles) } }),
  getVaultDashApiOptions: async () => ({
    data: { list: profiles.map(({ id, name, warehouse_id }) => ({ id, name, warehouse_id })) }
  }),
  saveVaultDashApi: async (value) => {
    saves.push(clone(value))
    return { data: { ...value, id: value.id || '100000000000000003', upload_key: '********' } }
  },
  deleteVaultDashApi: async () => ({ data: '已删除' })
}
const noop = () => {}
function setup(relative, props = {}) {
  const filename = path.resolve(__dirname, '../src/views/Tg', relative)
  const { descriptor, errors } = parse(fs.readFileSync(filename, 'utf8'), { filename })
  assert.deepEqual(errors, [])
  const code = compile(compileScript(descriptor, { id: 'vaultdash-test' }).content)
  const module = { exports: {} }
  const imports = (name) => {
    if (name === 'vue')
      return {
        ...vue,
        onMounted: noop,
        onActivated: noop,
        onBeforeUnmount: noop,
        useModel: (p, key) => vue.toRef(p, key)
      }
    if (name === '@/api/tgvaultdash') return api
    if (name === 'element-plus')
      return new Proxy(
        { ElMessage: { error: noop, success: noop }, ElMessageBox: { confirm: async () => true } },
        { get: (target, key) => target[key] || noop }
      )
    throw new Error('Unexpected import ' + name)
  }
  vm.runInNewContext(code, { module, exports: module.exports, require: imports }, { filename })
  return module.exports.default.setup(props, { expose: noop })
}
;(async () => {
  const draft = {
    ...rules.defaultRules(),
    publish_mode: 'album',
    vaultdash_enabled: true,
    vaultdash_api_id: profiles[0].id
  }
  const saved = rules.rulesForSave(draft)
  assert.equal(rules.normalizeRules(saved).vaultdash_api_id, profiles[0].id)
  assert(!('upload_key' in saved) && !('vaultdash_api' in saved))
  for (const publish_mode of ['none', 'forward']) {
    const output = rules.rulesForSave({ ...draft, publish_mode })
    assert.equal(output.vaultdash_enabled, false)
    assert.equal(output.vaultdash_api_id, null)
  }
  assert.equal(rules.rulesForSave({ ...draft, vaultdash_enabled: false }).vaultdash_api_id, null)
  const settings = setup('AccountSettings/VaultDashSettings.vue')
  await settings.load()
  assert.equal(settings.profiles.value.length, 2)
  settings.edit(settings.profiles.value[0])
  settings.form.categories.push('草稿')
  assert.equal(settings.profiles.value[0].categories.length, 1)
  settings.form.name = 'API A edited'
  await settings.save()
  assert.equal(saves[0].id, profiles[0].id)
  assert.equal(saves[0].upload_key, '********')
  assert.equal(settings.profiles.value[1].name, 'API B')
  settings.edit()
  Object.assign(settings.form, { name: 'API C', warehouse_id: 67, upload_key: 'fake-test-key' })
  await settings.save()
  assert.equal(settings.profiles.value.length, 3)
  assert.equal(settings.profiles.value[0].upload_key, '********')
  await settings.remove(settings.profiles.value[0])
  assert.equal(settings.profiles.value.length, 2)
  const modelValue = vue.reactive({ ...saved })
  const picker = setup('DownloadTemplates/components/VaultDashOptions.vue', { modelValue })
  await picker.load()
  assert.equal(picker.options.value.length, 2)
  assert.equal(picker.rules.value.vaultdash_api_id, profiles[0].id)
  picker.rules.value.vaultdash_api_id = profiles[1].id
  assert.equal(modelValue.vaultdash_api_id, profiles[1].id)
  console.log(
    'VaultDash API: multiple profiles, isolated edits, masked keys, template selection and mode compatibility passed'
  )
})().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
