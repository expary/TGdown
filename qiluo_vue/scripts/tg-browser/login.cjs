// Run after a production build with node scripts/tg-browser/login.cjs [dist].
// Serve the bundle and all API fixtures in memory. Never submit a login or upload to a real server.
const assert = require('node:assert/strict')
const path = require('node:path')
const { chromium } = require('playwright-core')
const dist = path.resolve(process.argv[2] || 'dist')
const origin = 'http://tgdown.test'
const target = '/personal/personal-center?tab=profile&label=A%26B#photo'
const routes = [
  {
    path: '/dashboard',
    name: 'Dashboard',
    component: '#',
    meta: { title: '首页' },
    children: [
      {
        path: 'workplace',
        name: 'Workplace',
        component: 'views/Dashboard/Workplace',
        meta: { title: '工作台' }
      }
    ]
  }
]
const avatar = '/static/avatar/2026-01/photo.png'
const changed = '/static/avatar/2026-01/changed.png'
const avatarUrl = (file) => 'http://localhost:5001' + file
const fixture = path.resolve(__dirname, '../../src/assets/imgs/avatar.jpg')

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.TG_BROWSER_EXECUTABLE })
  try {
    const page = await browser.newPage({ locale: 'zh-CN', serviceWorkers: 'block' })
    page.setDefaultTimeout(8000)
    const calls = [],
      errors = []
    let denyMenu = false,
      denyLogin = true,
      uploaded = false
    page.on('pageerror', (e) => errors.push(e.message))
    await page.route('**/*', async (r) => {
      const request = r.request()
      const { origin: host, pathname } = new URL(request.url())
      if (host !== origin) {
        errors.push('Unexpected origin: ' + host)
        return r.abort()
      }
      if (pathname === avatar || pathname === changed) return r.fulfill({ path: fixture })
      if (!pathname.startsWith('/api/')) {
        const file = path.join(dist, pathname === '/' ? 'index.html' : pathname)
        return r.fulfill({ path: file })
      }
      calls.push(pathname)
      const ok = (data) => r.fulfill({ json: { message: 'ok', data } })
      const reject = () => r.fulfill({ status: 401, json: { message: 'Unauthorized', data: {} } })
      switch (pathname) {
        case '/api/sys/auth/get_captcha':
          return ok({ captcha_on_off: false })
        case '/api/sys/auth/login':
          return denyLogin
            ? reject()
            : ok({
                token: { token_type: 'test', token: 'mock', exp: Date.now() / 1000 + 300000 },
                userinfo: { username: 'Demo', avatar: avatarUrl(avatar) }
              })
        case '/api/sys/menu/all_router':
          return denyMenu ? reject() : ok(routes)
        case '/api/sys/roleapi/role_permission_list':
          return ok([])
        case '/api/sys/user/update_avatar':
          uploaded =
            request.method() === 'PUT' &&
            request.postDataJSON().avatar.startsWith('data:image/png;base64,')
          return ok(avatarUrl(changed))
        case '/api/sys/user/login_out':
          return ok({})
        case '/api/tg/account/list':
        case '/api/tg/download/tasks':
        case '/api/tg/download/templates':
        case '/api/tg/download/keyword-libraries':
          return ok({ total: 0, list: [] })
        default:
          errors.push('Unknown request: ' + pathname)
          return r.abort()
      }
    })
    const atLogin = async () => {
      await page.locator('.login-form').waitFor()
      const url = new URL(page.url().split('#')[1], origin)
      assert.equal(url.pathname, '/login')
      assert.equal(url.searchParams.get('redirect'), target)
      assert.equal(await page.locator('.v-logo').count(), 0)
    }
    const signIn = async () => {
      await page.locator('.login-form input').first().fill('Demo')
      await page.locator('.login-form input[type=password]').fill('test-only')
      await page.locator('.login-form button').click()
    }
    const checkImage = async (selector, file) => {
      await page.waitForFunction(
        ({ selector, file }) => {
          const image = document.querySelector(selector)
          return image?.naturalWidth > 0 && image.src === location.origin + file
        },
        { selector, file }
      )
    }
    const checkPhoto = async (file) => {
      await checkImage('.user-avatar img', file)
      await checkImage('.avatar .el-image__inner', file)
    }

    await page.goto(origin + '/#' + target, { waitUntil: 'networkidle' })
    await atLogin()
    assert.deepEqual(calls, ['/api/sys/auth/get_captcha'])
    await signIn()
    await page.getByText('Unauthorized', { exact: true }).waitFor()
    await atLogin()
    denyLogin = false
    await signIn()
    await checkPhoto(avatar)
    const remembered = await page.evaluate(() => JSON.parse(localStorage.getItem('user')).loginInfo)
    assert.deepEqual(remembered, { username: 'Demo' })
    assert.equal(new URL(page.url()).hash, '#' + target)
    console.log('PASS guest navigation, failed login and return with query and fragment')
    await page.locator('.avatar .el-image').click({ force: true })
    await checkImage('.cropper-canvas img', avatar)
    await page.getByRole('button', { name: '保存', exact: true }).last().click()
    await checkPhoto(changed)
    assert(uploaded)
    await page.reload({ waitUntil: 'networkidle' })
    await checkPhoto(changed)
    await page.goto(origin + '/#/dashboard/workplace')
    await checkImage('.workplace .avatar img', changed)
    await page.locator('.user-avatar').click()
    await page.getByText('锁定屏幕', { exact: true }).click()
    await checkImage('.v-lock-dialog img', changed)
    console.log('PASS avatar upload, reload, toolbar, workplace, cropper and lock dialog')

    await page.evaluate(() => {
      const state = JSON.parse(localStorage.getItem('user'))
      state.userToken.exp = 1
      localStorage.setItem('user', JSON.stringify(state))
    })
    calls.length = 0
    await page.goto('about:blank')
    await page.goto(origin + '/#' + target, { waitUntil: 'networkidle' })
    await atLogin()
    assert.deepEqual(calls, ['/api/sys/auth/get_captcha'])
    await signIn()
    await checkPhoto(avatar)
    denyMenu = true
    calls.length = 0
    await page.reload({ waitUntil: 'networkidle' })
    await atLogin()
    assert.deepEqual(calls, ['/api/sys/menu/all_router', '/api/sys/auth/get_captcha'])
    assert.deepEqual(errors, [])
    console.log('PASS expired login and rejected menu refresh with cached routes')
  } finally {
    await browser.close()
  }
}
run().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
