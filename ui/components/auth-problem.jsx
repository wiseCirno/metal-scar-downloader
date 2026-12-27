import { invoke } from "@tauri-apps/api/core"
import { Copy, ExternalLink, PanelsTopLeft, ShieldCheck, Smartphone } from "lucide-react"
import { useEffect, useRef, useState } from "react"
import packageJson from "#/package.json"
import { Button } from "@/components/button"
import { authIssue, useI18n } from "@/utils/i18n"

const endpoints = {
  send_sms: "/captcha/sent",
  login: "/login/cellphone",
  qr_key: "/login/qr/key",
  qr_create: "/login/qr/create",
  qr_check: "/login/qr/check",
  check_session: "/login/status",
  verify_qr: "/verify/getQr",
  verify_status: "/verify/qrcodestatus",
}

function details(issue, t) {
  return [
    t(`authStage_${issue.stage}`),
    issue.upstream !== null && `${t("authUpstream")} ${issue.upstream}`,
    endpoints[issue.stage],
    issue.code,
  ]
    .filter(Boolean)
    .join(" · ")
}

function Failure({ issue }) {
  const { t } = useI18n()
  return (
    <div className="select-text cursor-text">
      <div className="font-semibold text-red-300">
        {t(`authStage_${issue.stage}`)}
        {issue.upstream !== null && ` · ${t("authUpstream")} ${issue.upstream}`}
      </div>
      <p className="mt-1">{t(issue.code)}</p>
      <div className="mt-1 font-mono text-xs break-all text-secondary">
        {[endpoints[issue.stage], issue.code].filter(Boolean).join(" · ")}
      </div>
    </div>
  )
}

function MobilePage({ rows, disabled, onRetry }) {
  const { t } = useI18n()
  const panel = useRef(null)
  useEffect(() => {
    panel.current?.scrollIntoView({ block: "nearest" })
  }, [])
  // Keep a four-module white quiet zone on every edge, including in dark mode.
  const size = rows.length + 8
  const path = rows
    .map((row, y) =>
      Array.from(row.matchAll(/1+/g), (part) => {
        const width = part[0].length
        return `M${part.index + 4} ${y + 4}h${width}v1h-${width}z`
      }).join(""),
    )
    .join("")
  return (
    <div ref={panel} className="flex items-center gap-5 scroll-my-4">
      <svg
        role="img"
        aria-label={t("authMobilePage")}
        className="size-56 shrink-0"
        shapeRendering="crispEdges"
        viewBox={`0 0 ${size} ${size}`}
      >
        <title>{t("authMobilePage")}</title>
        <rect width={size} height={size} fill="white" />
        <path d={path} fill="black" />
      </svg>
      <div className="flex flex-col gap-2 items-start">
        <p className="font-semibold">{t("authMobileTitle")}</p>
        <p>{t("authMobileHint")}</p>
        <p className="text-xs text-amber-200">{t("authMobilePrivate")}</p>
        {onRetry && (
          <Button type="button" disabled={disabled} onClick={onRetry} className="h-8 mt-1 px-3 text-xs">
            {t("authMobileRetry")}
          </Button>
        )}
      </div>
    </div>
  )
}

export function AuthProblem({ issue, disabled, run, onVerified, onRetry, children }) {
  const { t } = useI18n()
  const [copyLabel, setCopyLabel] = useState("authCopy")
  const [qr, setQr] = useState(null)
  const [extra, setExtra] = useState(null)
  const [scanned, setScanned] = useState(false)
  const [opened, setOpened] = useState(false)
  const [inApp, setInApp] = useState(false)
  const [mobile, setMobile] = useState(null)
  const [usedMobile, setUsedMobile] = useState(false)

  useEffect(() => {
    if (!inApp) return
    return () => {
      invoke("netease_close_verification").catch(() => {})
    }
  }, [inApp])

  useEffect(() => {
    if (!mobile) return
    const timer = setTimeout(() => {
      setMobile(null)
      setExtra(authIssue("NETEASE_VERIFY_EXPIRED", "mobile_page"))
    }, mobile.expires_in_ms)
    return () => clearTimeout(timer)
  }, [mobile])

  const copy = async () => {
    // Never serialize the command arguments, server response or QR image.
    const lines = [issue, extra].filter(Boolean).map((item) => details(item, t))
    if (issue.code === "NETEASE_VERIFICATION_REQUIRED") {
      lines.push(
        `page=${issue.page} · in_app_opened=${inApp} · desktop_opened=${opened} · mobile_shown=${usedMobile} · server_qr=${issue.verification}`,
      )
    }
    try {
      await navigator.clipboard.writeText([`${packageJson.name} ${packageJson.version}`, ...lines].join("\n"))
      setCopyLabel("authCopied")
    } catch {
      setCopyLabel("authSelect")
    }
  }

  const showMobile = () =>
    run("verify", async () => {
      if (mobile) {
        setMobile(null)
        return
      }
      setCopyLabel("authCopy")
      try {
        const image = await invoke("netease_mobile_verification")
        const rows = image?.rows
        if (
          !Array.isArray(rows) ||
          rows.length < 21 ||
          rows.length > 177 ||
          !rows.every((row) => typeof row === "string" && row.length === rows.length && /^[01]+$/.test(row)) ||
          !Number.isInteger(image.expires_in_ms) ||
          image.expires_in_ms < 1 ||
          image.expires_in_ms > 600000
        ) {
          throw new Error("NETEASE_RESPONSE")
        }
        setQr(null)
        setScanned(false)
        setMobile(image)
        setUsedMobile(true)
      } catch (error) {
        setExtra(authIssue(error, "mobile_page"))
      }
    })

  const openPage = (embedded) =>
    run("verify", async () => {
      setCopyLabel("authCopy")
      try {
        await invoke(embedded ? "netease_verify_in_app" : "netease_open_verification")
        if (embedded) setInApp(true)
        else setOpened(true)
      } catch (error) {
        setExtra(authIssue(error, embedded ? "verify_window" : "verify_page"))
      }
    })

  const verify = () =>
    run("verify", async () => {
      setCopyLabel("authCopy")
      setExtra(null)
      try {
        if (!qr) {
          const image = await invoke("netease_verification_qr")
          if (typeof image !== "string" || !image.startsWith("data:image/png;base64,"))
            throw new Error("NETEASE_RESPONSE")
          setQr(image)
          return
        }
        const result = await invoke("netease_verification_status")
        if (result === "verified") onVerified()
        else if (result === "scanned" || result === "waiting") setScanned(result === "scanned")
        else throw new Error("NETEASE_RESPONSE")
      } catch (error) {
        const failure = authIssue(error, qr ? "verify_status" : "verify_qr")
        setExtra(failure)
        if (failure.code === "NETEASE_VERIFY_EXPIRED") setQr(null)
      }
    })

  const canVerify =
    issue.verification &&
    !mobile &&
    !["NETEASE_VERIFY_EXPIRED", "NETEASE_VERIFY_LOGIN", "NETEASE_RATE_LIMIT"].includes(extra?.code)
  const canOpen = issue.page && !mobile && extra?.code !== "NETEASE_VERIFY_EXPIRED"
  return (
    <>
      {!mobile && !(qr && canVerify) && children}
      <div className="flex flex-col gap-3 border-l-2 border-red-400 bg-red-400/5 px-4 py-3">
        <div role="alert" className="space-y-3">
          <Failure issue={issue} />
          {extra && <Failure issue={extra} />}
        </div>
        {opened && !mobile && <p role="status">{t("authPageHint")}</p>}
        {inApp && canOpen && <p role="status">{t("authWindowHint")}</p>}
        {mobile && <MobilePage rows={mobile.rows} disabled={disabled} onRetry={onRetry} />}
        {qr && canVerify && (
          <div className="flex items-center gap-4">
            <img src={qr} className="size-40 shrink-0 bg-white" alt={t("authShowQr")} draggable={false} />
            <p role="status">{t(scanned ? "authScanned" : "authScan")}</p>
          </div>
        )}
        <div className="flex items-center gap-3 flex-wrap">
          {canOpen && (
            <Button
              type="button"
              onClick={() => openPage(true)}
              disabled={disabled}
              className="h-8 text-xs bg-primary text-background hover:text-background hover:bg-white"
            >
              <PanelsTopLeft size={14} />
              {t("authInApp")}
            </Button>
          )}
          {inApp && canOpen && onRetry && issue.stage === "login" && (
            <Button type="button" disabled={disabled} onClick={onRetry} className="h-8 text-xs">
              {t("authMobileRetry")}
            </Button>
          )}
          {issue.page && extra?.code !== "NETEASE_VERIFY_EXPIRED" && (
            <Button type="button" onClick={showMobile} disabled={disabled} className="h-8 text-xs">
              <Smartphone size={14} />
              {t(mobile ? "authMobileHide" : "authMobilePage")}
            </Button>
          )}
          {canOpen && (
            <Button type="button" onClick={() => openPage(false)} disabled={disabled} className="h-8 text-xs">
              <ExternalLink size={14} />
              {t("authOpenPage")}
            </Button>
          )}
          {canVerify && (
            <Button type="button" onClick={verify} disabled={disabled} className="h-8 text-xs">
              <ShieldCheck size={14} />
              {t(qr ? "authCheckQr" : "authShowQr")}
            </Button>
          )}
          {canVerify && qr && (
            <Button
              type="button"
              disabled={disabled}
              onClick={() => {
                setQr(null)
                setScanned(false)
              }}
              className="h-8 text-xs"
            >
              {t("authQrHide")}
            </Button>
          )}
          <button
            type="button"
            className="cursor-pointer inline-flex items-center gap-1.5 text-xs hover:text-white"
            onClick={copy}
          >
            <Copy size={13} />
            {t(copyLabel)}
          </button>
        </div>
      </div>
    </>
  )
}
