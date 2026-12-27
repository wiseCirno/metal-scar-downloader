// Run after prepare-netease-api. Exercise the shipped modules without SMS,
// account credentials, media requests or access to a real user's cache.
const assert = require("node:assert/strict")
const { spawnSync } = require("node:child_process")
const fs = require("node:fs")
const os = require("node:os")
const path = require("node:path")
const { test, after } = require("node:test")

const runtime = path.resolve(__dirname, "../src/resources/netease-api")
const cache = fs.mkdtempSync(path.join(os.tmpdir(), "msr-api-test-"))
after(() => fs.rmSync(cache, { recursive: true, force: true }))
process.env.TEMP = process.env.TMP = process.env.TMPDIR = cache
delete process.env.NETEASE_COOKIE
fs.writeFileSync(path.join(cache, "anonymous_token"), "")
const api = require(path.join(runtime, "lib/api.cjs"))
const manifest = require("../runtime/netease-api/package.json")

test("the embedded client exposes exactly the desktop endpoints", async () => {
  assert.equal(api.version, manifest.dependencies.NeteaseCloudMusicApi)
  assert.equal(fs.existsSync(path.join(runtime, "node_modules")), false)
  const queries = {
    captcha_sent: { phone: "123456", ctcode: "44" },
    login_cellphone: { phone: "123456", countrycode: "44", captcha: "000001" },
    login_qr_key: {},
    login_qr_create: { key: "fixture-key", qrimg: true },
    login_qr_check: { key: "fixture-key" },
    login_status: {},
    verify_getQr: { vid: 1, type: 2, token: "fixture-token", evid: "event", sign: "signature" },
    verify_qrcodestatus: { qr: "test-qr" },
    logout: {},
    artist_songs: { id: "123", offset: 100, limit: 20 },
    album: { id: "123" },
    song_detail: { ids: "123" },
    song_download_url_v1: { id: "123", level: "lossless" },
    song_download_url: { id: "123", br: 320000 },
    lyric: { id: "123" },
  }
  assert.deepEqual(api.methods.sort(), Object.keys(queries).sort())
  for (const [method, query] of Object.entries(queries)) {
    let calls = 0
    const anonymous = method === "captcha_sent" || method === "login_cellphone" || method.startsWith("login_qr_")
    const cookie = anonymous ? "" : "MUSIC_U=fixture==; __csrf=example"
    const result = await api.call(method, { ...query, cookie }, async (route, data, options) => {
      calls++
      assert.ok(route.startsWith("/api/"))
      assert.equal(options.timeout, 25000)
      if (/^(login_|captcha_|verify_|logout$)/.test(method)) {
        assert.equal(options.crypto, "weapi")
        assert.equal(options.randomCNIP, false)
      }
      assert.equal(options.cookie?.MUSIC_U, cookie ? "fixture==" : undefined)
      if (method === "artist_songs" || method === "album") {
        assert.equal(options.crypto, "weapi")
        assert.equal(options.randomCNIP, false)
        assert.equal(options.cookie.__csrf, "example")
      }
      if (method === "artist_songs") {
        assert.equal(data.id, "123")
        assert.equal(data.offset, 100)
        assert.equal(data.limit, 20)
      }
      if (method === "captcha_sent") assert.equal(data.ctcode, "44")
      if (method === "login_qr_key") {
        assert.equal(data.type, 3)
        return { status: 200, body: { code: 200, unikey: "fixture-key" }, cookie: [] }
      }
      if (method === "login_qr_check") {
        assert.deepEqual(data, { key: "fixture-key", type: 3 })
        return { status: 200, body: { code: 803 }, cookie: ["MUSIC_U=test; Path=/"] }
      }
      if (method === "login_cellphone") {
        assert.equal(data.countrycode, "44")
        assert.equal(data.captcha, "000001")
        assert.equal(data.password, undefined)
      }
      if (method === "verify_getQr") {
        assert.deepEqual(JSON.parse(data.params), { event_id: "event", sign: "signature" })
        assert.equal(data.verifyConfigId, 1)
        assert.equal(data.verifyType, 2)
        assert.equal(data.token, "fixture-token")
        return { body: { code: 200, data: { qrCode: "test-qr" } } }
      }
      if (method === "verify_qrcodestatus") assert.equal(data.qrCode, "test-qr")
      if (method === "song_download_url_v1") assert.equal(data.level, "lossless")
      if (method === "song_download_url") assert.equal(data.br, 320000)
      return { status: 200, body: { code: 200, account: { id: 7 } }, cookie: ["MUSIC_U=fixture; Path=/"] }
    })
    assert.equal(calls, method === "login_qr_create" ? 0 : 1)
    if (method === "login_qr_key") assert.equal(result.body.data.unikey, "fixture-key")
    if (method === "login_qr_create") {
      assert.match(result.body.data.qrurl, /^https:\/\/music\.163\.com\/login\?codekey=fixture-key&chainId=.+/)
      assert.match(result.body.data.qrimg, /^data:image\/png;base64,iVBOR/)
    }
    if (method === "login_qr_check") {
      assert.equal(result.body.code, 803)
      assert.deepEqual(result.cookie, ["MUSIC_U=test; Path=/"])
    }
    if (method === "login_cellphone") assert.equal(result.body.cookie, "MUSIC_U=fixture; Path=/")
    if (method === "login_status") assert.equal(result.body.data.account.id, 7)
    if (method === "verify_getQr") assert.match(result.body.data.qrimg, /^data:image\/png;base64,/)
  }
})

test("login QR polling preserves intermediate codes, challenges and transport failures", async () => {
  for (const code of [800, 801, 802]) {
    const reply = await api.call("login_qr_check", { key: "test" }, async () => ({ body: { code }, cookie: [] }))
    assert.equal(reply.body.code, code)
  }
  for (const error of [
    { status: 400, body: { code: -462, data: { verifyToken: "test" } } },
    { status: 502, body: { msg: "timeout" } },
  ]) {
    await assert.rejects(
      api.call("login_qr_check", { key: "test" }, async () => {
        throw error
      }),
      (e) => e === error,
    )
  }
})

test("the JSON-lines bridge rejects unexpected options and hides transport errors", () => {
  const requests = [
    ["health", {}],
    ["__proto__", {}],
    ["login_status", { domain: "https://example.invalid" }],
    ["login_status", {}],
    ["login_cellphone", { captcha: "000001" }],
    ["logout", {}],
    ["captcha_sent", {}],
    ["verify_getQr", {}],
    ["verify_qrcodestatus", {}],
    ["login_qr_key", {}],
    ["login_qr_create", { key: "test", qrimg: true }],
    ["login_qr_check", { key: "test" }],
  ]
  const input = requests.map(([method, query], id) => JSON.stringify({ id, method, query })).join("\n")
  const script = `
    const api = require("./lib/api.cjs")
    api.call = async method => {
      if (process.env.NETEASE_COOKIE) throw new Error("inherited credentials")
      if (method === "login_status") throw {status:502,body:{code:502,msg:"sensitive test message"}}
      if (method === "login_cellphone") return {status:200,body:{code:502}}
      if (method === "captcha_sent") throw {status:502,body:{msg:"timeout sensitive"}}
      if (method === "verify_getQr") throw {status:502,body:{msg:"getaddrinfo ENOTFOUND sensitive"}}
      if (method === "verify_qrcodestatus") throw {status:502,body:{msg:"certificate expired sensitive"}}
      return {status:200,body:{code:200}}
    }
    require("./bridge.cjs")
  `
  const result = spawnSync(process.execPath, ["-e", script], {
    cwd: runtime,
    input,
    env: { ...process.env, NETEASE_COOKIE: "MUSIC_U=fixture" },
    timeout: 15000,
    encoding: "utf8",
  })
  assert.equal(result.status, 0, result.stderr)
  assert.doesNotMatch(result.stdout + result.stderr, /sensitive|fixture/)
  const replies = result.stdout
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line))
  assert.deepEqual(
    replies.map((reply) => reply.id),
    requests.map((_, i) => i),
  )
  assert.deepEqual(
    replies.map((reply) => reply.error || reply.body.code),
    [
      200,
      "NETEASE_REQUEST",
      "NETEASE_REQUEST",
      "NETEASE_NETWORK",
      502,
      200,
      "NETEASE_TIMEOUT",
      "NETEASE_DNS",
      "NETEASE_TLS",
      200,
      200,
      200,
    ],
  )
})
