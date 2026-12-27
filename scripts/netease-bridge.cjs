"use strict"

// A private JSON-lines transport. Upstream diagnostics must never reach IPC or disk.
const fs = require("node:fs")
const path = require("node:path")
const os = require("node:os")
const crypto = require("node:crypto")
const readline = require("node:readline")
for (const name of ["log", "info", "debug", "warn", "error", "trace"]) console[name] = () => {}
const MAX_LINE = 1024 * 1024
const queryKeys = new Set([
  "phone",
  "ctcode",
  "countrycode",
  "captcha",
  "sca",
  "id",
  "ids",
  "limit",
  "offset",
  "order",
  "br",
  "level",
  "cookie",
  "randomCNIP",
  "vid",
  "type",
  "token",
  "evid",
  "sign",
  "qr",
  "key",
  "qrimg",
])
let api
try {
  // Empty cookies must stay anonymous, even when the host sets a default.
  delete process.env.NETEASE_COOKIE
  const cache = os.tmpdir()
  fs.mkdirSync(cache, { recursive: true, mode: 0o700 })
  // util/request expects this file to be initialized by upstream main.js.
  const token = path.join(cache, "anonymous_token")
  if (!fs.existsSync(token)) fs.writeFileSync(token, "", { flag: "wx", mode: 0o600 })
  const identityPath = path.join(cache, "desktop-device.json")
  let identity
  try {
    identity = JSON.parse(fs.readFileSync(identityPath, "utf8")).deviceId
  } catch {}
  if (typeof identity !== "string" || !/^[0-9a-f]{32}$/.test(identity)) {
    identity = crypto.randomBytes(16).toString("hex")
    fs.writeFileSync(identityPath, JSON.stringify({ deviceId: identity }), { mode: 0o600 })
  }
  global.deviceId = identity
  api = require("./lib/api.cjs")
} catch {
  api = null
}

function send(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`)
}
function transportError(message) {
  if (typeof message === "string") {
    if (/timeout|ETIMEDOUT|ECONNABORTED/i.test(message)) return "NETEASE_TIMEOUT"
    if (/getaddrinfo|ENOTFOUND|EAI_AGAIN/i.test(message)) return "NETEASE_DNS"
    if (/certificate|CERT_|\bTLS\b|\bSSL\b/i.test(message)) return "NETEASE_TLS"
  }
  return "NETEASE_NETWORK"
}
function normalize(response) {
  if (
    !response ||
    typeof response.body !== "object" ||
    response.body === null ||
    Buffer.isBuffer(response.body) ||
    Array.isArray(response.body)
  ) {
    return { error: "NETEASE_RESPONSE" }
  }
  return {
    body: response.body,
    cookies: Array.isArray(response.cookie) ? response.cookie.filter((value) => typeof value === "string") : [],
  }
}
async function dispatch(request) {
  const { id, method, query } = request || {}
  if (!Number.isSafeInteger(id) || !query || typeof query !== "object" || Array.isArray(query)) {
    return { id: Number.isSafeInteger(id) ? id : 0, error: "NETEASE_REQUEST" }
  }
  if (!api) return { id, error: "NETEASE_API_UNAVAILABLE" }
  if (method === "health") {
    return { id, body: { code: 200, version: api.version, node: process.versions.node }, cookies: [] }
  }
  if (
    !api.methods.includes(method) ||
    Object.keys(query).some((key) => !queryKeys.has(key)) ||
    (query.cookie !== undefined && typeof query.cookie !== "string")
  )
    return { id, error: "NETEASE_REQUEST" }
  try {
    const response = await api.call(method, query)
    return { id, ...normalize(response) }
  } catch (response) {
    // Business code 502 resolves with status 200. A rejected
    // 502 comes from the transport and its raw error message is private.
    if (response?.status === 502) return { id, error: transportError(response?.body?.msg) }
    if (response?.body && typeof response.body === "object") {
      return { id, ...normalize(response) }
    }
    return { id, error: "NETEASE_NETWORK" }
  }
}

const lines = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
let chain = Promise.resolve()
lines.on("line", (line) => {
  chain = chain
    .then(async () => {
      if (Buffer.byteLength(line) > MAX_LINE) {
        send({ id: 0, error: "NETEASE_REQUEST" })
        return
      }
      let request
      try {
        request = JSON.parse(line)
      } catch {
        send({ id: 0, error: "NETEASE_REQUEST" })
        return
      }
      send(await dispatch(request))
    })
    .catch(() => send({ id: 0, error: "NETEASE_API_UNAVAILABLE" }))
})
lines.on("close", () => {
  chain.finally(() => process.stdout.end())
})
process.on("uncaughtException", () => {
  process.exit(1)
})
process.on("unhandledRejection", () => {
  process.exit(1)
})
