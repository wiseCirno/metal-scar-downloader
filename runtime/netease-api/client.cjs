// The upstream main.js enumerates every endpoint and loads the HTTP server.
// Keep its cookie conversion and request implementation, with static imports
// so the desktop worker only ships the endpoints it actually uses.
const { cookieToJson } = require("NeteaseCloudMusicApi/util")
const request = require("NeteaseCloudMusicApi/util/request")
const { version } = require("NeteaseCloudMusicApi/package.json")

const endpoints = {
  captcha_sent: require("NeteaseCloudMusicApi/module/captcha_sent"),
  login_cellphone: require("NeteaseCloudMusicApi/module/login_cellphone"),
  login_qr_key: require("NeteaseCloudMusicApi/module/login_qr_key"),
  login_qr_create: require("NeteaseCloudMusicApi/module/login_qr_create"),
  login_qr_check: require("NeteaseCloudMusicApi/module/login_qr_check"),
  login_status: require("NeteaseCloudMusicApi/module/login_status"),
  verify_getQr: require("NeteaseCloudMusicApi/module/verify_getQr"),
  verify_qrcodestatus: require("NeteaseCloudMusicApi/module/verify_qrcodestatus"),
  logout: require("NeteaseCloudMusicApi/module/logout"),
  artist_songs: require("NeteaseCloudMusicApi/module/artist_songs"),
  album: require("NeteaseCloudMusicApi/module/album"),
  song_detail: require("NeteaseCloudMusicApi/module/song_detail"),
  song_download_url_v1: require("NeteaseCloudMusicApi/module/song_download_url_v1"),
  song_download_url: require("NeteaseCloudMusicApi/module/song_download_url"),
  lyric: require("NeteaseCloudMusicApi/module/lyric"),
}

function call(method, query, transport = request) {
  if (!Object.hasOwn(endpoints, method)) throw new Error("NETEASE_REQUEST")
  const options = { ...query, cookie: cookieToJson(query.cookie || ""), timeout: 25000 }
  // Keep sign-in and the catalog on the same web session. In 4.34.1
  // platform only affects the local QR image, not the request transport.
  if (/^(login_|captcha_|verify_|logout$)/.test(method) || method === "artist_songs" || method === "album") {
    options.crypto = "weapi"
    options.randomCNIP = false
  }
  if (method === "login_qr_create") options.platform = "web"
  // 4.34.1 accesses an out-of-scope result in login_qr_check's catch block.
  // Preserve the transport rejection (including any verification challenge).
  if (method === "login_qr_check") {
    let rejection
    return endpoints[method](options, async (...args) => {
      try {
        return await transport(...args)
      } catch (error) {
        rejection = error
        throw error
      }
    }).catch((error) => {
      throw rejection ?? error
    })
  }
  // verify_getQr unconditionally generates a PNG. Keep the actual rejection
  // when the transport resolves an error response without a QR code.
  const requestQr = async (...args) => {
    const reply = await transport(...args)
    if (Number(reply?.body?.code) !== 200 || !reply?.body?.data?.qrCode) throw reply
    return reply
  }
  return endpoints[method](options, method === "verify_getQr" ? requestQr : transport)
}

module.exports = { call, version, methods: Object.keys(endpoints) }
