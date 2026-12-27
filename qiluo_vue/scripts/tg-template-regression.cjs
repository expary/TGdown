const fs = require('node:fs')
const vm = require('node:vm')
const assert = require('node:assert/strict')
const projectRequire = require('node:module').createRequire(
  require('node:path').resolve(__dirname, '../package.json')
)
const vue = projectRequire('vue')
const { parse, compileScript } = projectRequire('vue/compiler-sfc')
const { compile, loadModule, taskMode, rules } = require('./tg-template-modules.cjs')
const messages = []
const callbacks = [],
  calls = { groups: [], saves: [], libraries: [] }
const defer = () => {
  let resolve
  const promise = new Promise((r) => (resolve = r))
  return { promise, resolve }
}
let saveDeferred, libraryDeferred
const list = async () => ({ data: { list: [] } })
const api = {
  GetTgAccountList: list,
  GetTgDownloadTemplates: list,
  GetTgKeywordLibraries: list,
  GetTgGroups: (args) => {
    const d = defer()
    calls.groups.push({ args, ...d })
    return d.promise
  },
  SaveTgDownloadTemplate: (args) => {
    calls.saves.push(JSON.parse(JSON.stringify(args)))
    return saveDeferred?.promise || Promise.resolve({ data: { id: 'saved' } })
  },
  SaveTgKeywordLibrary: (args) => {
    calls.libraries.push(JSON.parse(JSON.stringify(args)))
    return libraryDeferred?.promise || Promise.resolve({ data: { id: 'library' } })
  }
}
const noop = () => {}
function setup(name, props = {}) {
  const filename = require('node:path').resolve(
    __dirname,
    '../src/views/Tg/DownloadTemplates',
    name
  )
  const { descriptor, errors } = parse(fs.readFileSync(filename, 'utf8'), { filename })
  assert.deepEqual(errors, [])
  const code = compile(compileScript(descriptor, { id: 'audit' }).content)
  const module = { exports: {} }
  const imports = (name) => {
    if (name === 'vue')
      return {
        ...vue,
        onMounted: noop,
        onBeforeUnmount: (fn) => callbacks.push(fn),
        useModel: (props, key) => vue.toRef(props, key)
      }
    if (name === '../../selection-pages') return loadModule('selection-pages.ts')
    if (name === '../task-mode') return taskMode
    if (name === './rules') return rules
    if (name === 'vue-router') return { useRouter: () => ({ push: noop }) }
    if (name === 'element-plus')
      return new Proxy(
        {
          ElMessage: new Proxy(
            {},
            { get: (_, kind) => (message) => messages.push([kind, message]) }
          )
        },
        { get: (t, k) => t[k] || noop }
      )
    if (name.startsWith('@/api/')) return api
    if (name.startsWith('@/components/') || name.endsWith('.vue')) return {}
    throw new Error('Unexpected import ' + name)
  }
  vm.runInNewContext(code, { module, exports: module.exports, require: imports }, { filename })
  return module.exports.default.setup(props, { expose: noop })
}
const s = setup('DownloadTemplates.vue')
const flush = async () => {
  await vue.nextTick()
  await Promise.resolve()
  await Promise.resolve()
}
const template = () => ({
  id: 't',
  name: 'Template',
  remark: '',
  initial_limit: 50,
  order: 'desc',
  media_types: ['image'],
  caption_keywords: ['keep'],
  rules: {
    ...rules.defaultRules(),
    group_mode: 'album',
    exclude_keywords: ['original'],
    caption_replacements: [{ from: 'one', to: 'two' }],
    preview_account_id: 'A',
    preview_target_chat_id: 'saved-chat',
    preview_target_chat_type: 'channel'
  }
})
const passed = []
;(async () => {
  assert(!s.mediaOptions.some((x) => x.value === 'message'))
  for (const count of [0, 1, 9, 12, 36]) {
    const draft = {
      ...rules.defaultRules(),
      publish_mode: 'album',
      preview_enabled: true,
      preview_frame_count: count
    }
    draft.frame_mode = 'interval'
    draft.frame_interval_secs = 60
    const reopened = rules.normalizeRules(rules.rulesForSave(draft))
    assert.equal(reopened.frame_mode, 'interval')
    assert.equal(reopened.preview_frame_count, count)
    assert.equal(reopened.frame_interval_secs, 60)
  }
  passed.push('interval preview exposes its saved cap and preserves clip-only templates')
  const original = template()
  s.openEdit(original)
  await flush()
  s.rules.value.exclude_keywords.push('draft')
  s.rules.value.caption_replacements[0].to = 'changed'
  assert.equal(original.rules.exclude_keywords.join(','), 'original')
  assert.equal(original.rules.caption_replacements[0].to, 'two')
  assert.equal(s.rules.value.group_mode, 'album')
  passed.push('media support and isolated template edits')
  assert.equal(calls.groups.length, 0)
  const preview = setup('components/PreviewOptions.vue', {
    get modelValue() {
      return s.rules.value
    }
  })
  const accountAPI = api.GetTgAccountList
  api.GetTgAccountList = async ({ page_num }) => ({
    data: {
      total: 101,
      list:
        page_num === 1
          ? Array.from({ length: 100 }, (_, i) => ({ id: String(i + 1) }))
          : [{ id: '101' }]
    }
  })
  await preview.loadPreviewAccounts()
  assert.equal(preview.tgAccounts.value[100].id, '101')
  api.GetTgAccountList = accountAPI
  passed.push('preview accounts include the final page')
  const a = calls.groups.at(-1)
  s.rules.value.preview_account_id = 'B'
  preview.handlePreviewAccountChange()
  await flush()
  const b = calls.groups.at(-1)
  assert.equal(b.args.id, 'B')
  assert.equal(s.rules.value.preview_target_chat_id, null)
  b.resolve({ data: [{ peer_id: 'b', chat_type: 'channel', title: 'B' }] })
  await flush()
  a.resolve({ data: [{ peer_id: 'a', chat_type: 'channel', title: 'A' }] })
  await flush()
  assert.equal(preview.previewGroups.value[0].peer_id, 'b')
  assert.equal(preview.previewGroupsLoading.value, false)
  passed.push('account B remains selected after account A response finishes last')
  s.dialogVisible.value = false
  s.openEdit(original)
  await flush()
  calls.groups.at(-1).resolve({ data: [] })
  await flush()
  assert.equal(s.rules.value.preview_target_chat_id, 'saved-chat')
  assert.equal(s.rules.value.exclude_keywords.join(','), 'original')
  passed.push('cancel and reopen restore data, missing group retains saved target')
  s.keywordDraft.value = 'composing'
  s.handleKeywordKeydown({
    key: 'Enter',
    isComposing: true,
    preventDefault() {
      throw Error('IME prevented')
    }
  })
  assert.equal(s.keywordDraft.value, 'composing')
  s.keywordDraft.value = ' caption draft '
  s.excludeKeywordDraft.value = ' excluded draft '
  saveDeferred = defer()
  const saving = s.saveTemplate()
  const payload = calls.saves.at(-1)
  assert.deepEqual(payload.caption_keywords, ['keep', 'caption draft'])
  assert.deepEqual(payload.rules.exclude_keywords, ['original', 'excluded draft'])
  s.dialogVisible.value = false
  s.openCreate()
  await flush()
  saveDeferred.resolve({ data: { id: 'saved' } })
  await saving
  assert.equal(s.dialogVisible.value, true)
  passed.push('draft keywords saved, IME ignored, previous save leaves reopened editor open')
  s.form.name = 'New template'
  saveDeferred = defer()
  const pendingEdit = s.saveTemplate()
  s.form.remark = 'typed after sending'
  s.keywordDraft.value = 'pending tag'
  saveDeferred.resolve({ data: { id: 'new-id' } })
  await pendingEdit
  assert.equal(s.dialogVisible.value, true)
  assert.equal(s.form.id, 'new-id')
  assert.equal(s.form.remark, 'typed after sending')
  assert.equal(s.keywordDraft.value, 'pending tag')
  assert.equal(messages.at(-1)[0], 'warning')
  saveDeferred = { promise: Promise.reject(new Error('failed')) }
  await s.saveTemplate()
  assert.equal(s.dialogVisible.value, true)
  assert.equal(s.saving.value, false)
  assert.equal(messages.at(-1)[0], 'error')
  saveDeferred = undefined
  await s.saveTemplate()
  assert.equal(calls.saves.at(-1).id, 'new-id')
  assert.deepEqual(calls.saves.at(-1).caption_keywords, ['pending tag'])
  assert.equal(s.dialogVisible.value, false)
  passed.push('edits while saving retain the draft and retry the same row after rejection')
  for (const publish_mode of ['none', 'album']) {
    const processing = {
      video_mode: 'transcode',
      video_width: 480,
      video_crf: 27,
      image_format: 'jpg',
      image_max_width: 320,
      image_quality: 61
    }
    const row = template()
    Object.assign(row.rules, processing, { publish_mode })
    s.openEdit(row)
    s.form.remark = 'only edit remark'
    await s.saveTemplate()
    for (const [key, value] of Object.entries(processing))
      assert.equal(calls.saves.at(-1).rules[key], value)
    s.openEdit(calls.saves.at(-1))
    s.form.rules.video_mode = 'original'
    s.form.rules.image_format = 'original'
    await s.saveTemplate()
    s.openEdit(calls.saves.at(-1))
    assert.equal(s.form.rules.video_mode, 'original')
    assert.equal(s.form.rules.image_format, 'original')
    s.dialogVisible.value = false
  }
  const invalid = template()
  invalid.unavailable_reason = 'missing 401'
  invalid.rules.keyword_library_id = '401'
  s.openEdit(invalid)
  assert.equal(s.libraryWarning.value, 'missing 401')
  const before = calls.saves.length
  await s.saveTemplate()
  assert.equal(calls.saves.length, before)
  s.form.rules.keyword_library_id = '402'
  await s.saveTemplate()
  assert.equal(calls.saves.at(-1).rules.keyword_library_id, '402')
  passed.push('processing options round-trip and invalid libraries require explicit correction')
  s.openCreate()
  s.openLibraryDialog()
  s.libraryForm.name = 'Library'
  s.libraryKeywordDraft.value = ' pending keyword '
  libraryDeferred = defer()
  const savingLibrary = s.saveLibrary()
  assert.deepEqual(calls.libraries.at(-1).keywords, ['pending keyword'])
  s.libraryDialogVisible.value = false
  s.openLibraryDialog()
  libraryDeferred.resolve({ data: { id: 'old-library' } })
  await savingLibrary
  assert.equal(s.libraryDialogVisible.value, true)
  assert.notEqual(s.rules.value.keyword_library_id, 'old-library')
  passed.push('library keyword draft saved and stale library save leaves new editor unchanged')
  const initialLoad = api.GetTgDownloadTemplates
  api.GetTgDownloadTemplates = async () => {
    throw new Error('模板读取失败')
  }
  s.templates.value = [original]
  await s.loadTemplates()
  assert.equal(s.loadError.value, '模板读取失败')
  assert.equal(s.templates.value[0].id, original.id)
  api.GetTgDownloadTemplates = initialLoad
  await s.loadTemplates()
  assert.equal(s.loadError.value, '')
  passed.push('template load failure retains saved rows and retry clears the error')
  const oldList = defer(),
    latestList = defer()
  let listRequests = 0
  api.GetTgDownloadTemplates = () => (++listRequests === 1 ? oldList.promise : latestList.promise)
  const older = s.loadTemplates(),
    latest = s.loadTemplates()
  latestList.resolve({ data: { list: [{ ...original, name: 'current' }] } })
  await latest
  oldList.resolve({ data: { list: [{ ...original, name: 'old' }] } })
  await older
  assert.equal(s.templates.value[0].name, 'current')
  api.GetTgDownloadTemplates = initialLoad
  passed.push('template lists ignore older responses')
  s.openCreate()
  s.applyPreset('publish')
  assert.equal(s.rules.value.backfill_mode, 'all')
  assert.equal(s.rules.value.daily_forward_limit, 50)
  s.rules.value.daily_forward_limit = 17
  for (const mode of ['publish', 'forward', 'download', 'publish']) {
    s.applyPreset(mode)
    const saved = rules.rulesForSave(s.rules.value)
    assert.equal(saved.daily_forward_limit, mode === 'download' ? undefined : 17)
    assert.equal(saved.backfill_mode, mode === 'download' ? 'count' : 'all')
  }
  s.openEdit(original)
  s.applyPreset('forward')
  assert.equal(s.rules.value.backfill_mode, 'count')
  assert.equal(s.form.initial_limit, original.initial_limit)
  assert.equal(taskMode.dailyLimit({publish_mode: 'album'}), 50)
  assert.equal(taskMode.dailyLimit({publish_mode: 'none'}), 0)
  const queued = { status: 'monitoring', rules: { publish_mode: 'forward', daily_forward_limit: 7 }, daily: { used: 6, queued: 9994, next_group: 2 } }
  assert.match(taskMode.dailySummary(queued), /今日已安排 6 . 7 条 · 排队 9994 条 · 明日续发/)
  queued.status = 'paused'
  assert.doesNotMatch(taskMode.dailySummary(queued), /明日续发/)
  queued.daily.next_group = 8
  queued.status = 'monitoring'
  assert.match(taskMode.dailySummary(queued), /明日续发/)
  queued.daily.used = 0
  assert.doesNotMatch(taskMode.dailySummary(queued), /明日续发/)
  passed.push('daily forwarding limits are separate from the initial scope, queue and receipt counts')
  saveDeferred = undefined
  s.openEdit(original)
  Object.assign(s.rules.value, {
    download_mode: 'monitor',
    backfill_mode: 'date',
    backfill_date: '2025-01-02',
    group_mode: 'message',
    include_album_siblings: false,
    checksum_mode: 'md5',
    publish_mode: 'cover_reply',
    upload_mode: 'bot',
    preview_enabled: true,
    cleanup_local_files: true
  })
  s.activeTab.value = 'caption'
  s.applyPreset('forward')
  assert.equal(s.mode.value, 'forward')
  assert.equal(s.activeTab.value, 'scope')
  assert.equal(s.rules.value.preview_enabled, false)
  assert.equal(s.rules.value.cleanup_local_files, false)
  assert.equal(s.rules.value.upload_mode, 'account')
  s.applyPreset('download')
  assert.equal(s.rules.value.preview_enabled, false)
  assert.equal(s.rules.value.checksum_mode, 'md5')
  s.applyPreset('publish')
  assert.equal(s.rules.value.publish_mode, 'cover_reply')
  assert.equal(s.rules.value.upload_mode, 'bot')
  assert.equal(s.rules.value.preview_enabled, true)
  assert.equal(s.rules.value.cleanup_local_files, true)
  assert.equal(s.rules.value.download_mode, 'monitor')
  assert.equal(s.rules.value.backfill_date, '2025-01-02')
  assert.equal(s.rules.value.group_mode, 'message')
  assert.equal(s.rules.value.include_album_siblings, false)
  passed.push('switching modes keeps monitoring, filters and independent draft settings')
  const covers = {
    ...s.rules.value, group_mode: 'album', cover_count: 2, cover_source: 'video_reply', cover_reply_image_limit: 3
  }
  assert.equal(rules.rulesForSave(covers).cover_reply_image_limit, 3)
  assert.equal(rules.rulesForSave({ ...covers, cover_source: 'video' }).cover_reply_image_limit, undefined)
  assert.equal(rules.rulesForSave({ ...covers, publish_mode: 'album' }).cover_reply_image_limit, undefined)
  assert.equal(covers.cover_reply_image_limit, 3)
  assert.match(rules.coverSummary(covers), /生成 2 张新封面 · 视频与前 3 张原图同组回复/)
  assert.match(rules.coverSummary({ ...covers, cover_reply_image_limit: null }), /视频与全部原图同组回复/)
  assert.doesNotMatch(rules.coverSummary({ ...covers, group_mode: 'message' }), /同组回复/)
  assert.doesNotMatch(rules.coverSummary({ ...covers, image_send_mode: 'document' }), /同组回复/)
  passed.push('cover counts and original reply limits are independent and never leak to other modes')
  for (const publish_mode of ['none', 'forward', 'album']) {
    const draft = { ...s.rules.value, publish_mode, preview_enabled: false }
    const saved = rules.rulesForSave(draft)
    assert.equal(saved.backfill_mode, 'count')
    assert.equal(saved.backfill_date, null)
    assert.equal(draft.backfill_date, '2025-01-02')
    draft.download_mode = 'both'
    assert.equal(rules.rulesForSave(draft).backfill_date, '2025-01-02')
    draft.backfill_mode = 'all'
    assert.equal(rules.rulesForSave(draft).backfill_date, null)
  }
  passed.push('only active date filters are saved, including when editing a publishing template')
  Object.assign(s.rules.value, {
    filename_mode: 'template',
    filename_template: '',
    caption_mode: 'template',
    caption_template: '',
    bot_api_url: 'invalid',
    backfill_date: '',
    send_interval_secs: 8,
    keyword_library_id: 'lib'
  })
  s.applyPreset('forward')
  s.form.initial_limit = undefined
  await s.saveTemplate()
  const forward = calls.saves.at(-1)
  assert.equal(forward.rules.download_mode, 'monitor')
  assert.equal(forward.rules.publish_mode, 'forward')
  assert.equal(forward.rules.group_mode, 'message')
  assert.equal(forward.rules.send_interval_secs, 8)
  assert.equal(forward.rules.keyword_library_id, 'lib')
  assert.equal(forward.rules.preview_enabled, false)
  assert.equal(forward.rules.preview_target_chat_id, null)
  assert.equal(forward.rules.cleanup_local_files, false)
  assert.equal(forward.rules.checksum_mode, 'none')
  assert.equal(forward.rules.filename_mode, 'original')
  assert.equal(forward.rules.caption_mode, 'original')
  assert.equal(forward.rules.bot_api_url, 'https://api.telegram.org')
  assert.equal(forward.rules.backfill_mode, 'count')
  assert.equal(forward.rules.backfill_date, null)
  assert.equal(forward.initial_limit, 50)
  assert.deepEqual(forward.caption_keywords, ['keep'])
  assert.deepEqual(forward.media_types, ['image'])
  assert.deepEqual(forward.rules.exclude_keywords, ['original'])
  assert.equal(taskMode.rangeLabel(forward.rules, 50), '仅监听新消息')
  passed.push(
    'forward saves retain matching rules and omit hidden file, caption and preview drafts'
  )
  assert.equal(s.mediaLabel([], forward.rules), '文字和媒体')
  assert.equal(s.mediaLabel([], { ...forward.rules, min_size_mb: 1 }), '仅媒体')
  assert.equal(s.mediaLabel([], { ...forward.rules, max_size_mb: 10 }), '仅媒体')
  assert.equal(s.mediaLabel(['image'], forward.rules), '图片')
  assert.equal(s.mediaLabel([], null), '全部媒体')
  passed.push('forward template summaries exclude text when media size is constrained')
  const legacy = template()
  legacy.rules.preview_enabled = true
  s.openEdit(legacy)
  assert.equal(s.mode.value, 'publish')
  assert.equal(taskMode.modeLabel(s.rules.value), '仅发布视频预览')
  await s.saveTemplate()
  const savedPreview = calls.saves.at(-1).rules
  assert.equal(savedPreview.publish_mode, 'none')
  assert.equal(savedPreview.preview_enabled, true)
  assert.equal(savedPreview.preview_target_chat_id, 'saved-chat')
  passed.push('existing preview-only templates keep their saved target')
  s.openCreate()
  s.form.name = 'Local'
  s.applyPreset('publish')
  assert.equal(s.rules.value.publish_mode, 'album')
  assert.equal(s.rules.value.video_mode, 'compatible')
  assert.equal(s.rules.value.checksum_mode, 'sha256')
  const oldUpload = { ...s.rules.value, video_mode: 'original', checksum_rewrite: true }
  assert.equal(rules.normalizeRules(oldUpload).video_mode, 'original')
  for (const publish_mode of ['album', 'none', 'forward']) {
    const saved = rules.rulesForSave({ ...oldUpload, publish_mode })
    assert.equal(saved.checksum_rewrite, false)
  }
  assert.equal(rules.rulesForSave(s.rules.value).checksum, 'sha256')
  passed.push('new uploads use compatible MP4 and SHA-256, old settings cannot append hash markers')
  const publish = setup('components/PublishOptions.vue', { modelValue: s.rules.value })
  publish.selectPublishMode('none')
  assert.equal(s.mode.value, 'publish')
  assert.equal(s.rules.value.preview_enabled, true)
  s.applyPreset('download')
  s.rules.value.checksum_mode = 'sha256'
  await s.saveTemplate()
  const local = calls.saves.at(-1).rules
  assert.equal(local.publish_mode, 'none')
  assert.equal(local.preview_enabled, false)
  assert.equal(local.checksum, 'sha256')
  assert.equal(local.cleanup_local_files, false)
  passed.push(
    'new drafts are isolated, preview-only selection works and local mode keeps file settings'
  )
  s.rules.value.preview_account_id = 'Z'
  await flush()
  const z = calls.groups.at(-1)
  callbacks.forEach((fn) => fn())
  z.resolve({ data: [{ peer_id: 'stale', chat_type: 'channel' }] })
  await flush()
  assert(!preview.previewGroups.value.some((x) => x.peer_id === 'stale'))
  passed.push('unmount invalidates pending preview response')
  console.log(JSON.stringify({ passed: passed.length, cases: passed }, null, 2))
})().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
