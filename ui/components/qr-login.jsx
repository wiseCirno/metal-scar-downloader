import { invoke } from "@tauri-apps/api/core"
import { LoaderCircle, RefreshCw, ScanLine } from "lucide-react"
import { useEffect, useRef, useState } from "react"
import { AuthProblem } from "@/components/auth-problem"
import { Button } from "@/components/button"
import { authIssue, useI18n } from "@/utils/i18n"

const cancel = (id) => invoke("netease_qr_cancel", { id }).catch(() => {})

export function QrLogin({ disabled, run, onLogin, onRefresh }) {
  const { t } = useI18n()
  const [image, setImage] = useState(null)
  const [issue, setIssue] = useState(null)
  const [scanned, setScanned] = useState(false)
  const [checking, setChecking] = useState(false)
  const resume = useRef(null)

  useEffect(() => {
    let active = true
    let id
    let timer
    let expiry
    let pending = false

    const stop = () => {
      active = false
      clearTimeout(timer)
      clearTimeout(expiry)
      resume.current = null
      if (id !== undefined) cancel(id)
    }
    const fail = (error, stage) => {
      if (!active) return
      const problem = authIssue(error, stage)
      if (problem.code === "NETEASE_QR_EXPIRED" || problem.stage !== "qr_check") {
        stop()
        setImage(null)
      }
      setIssue(problem)
      setChecking(false)
    }
    const check = async () => {
      if (!active || pending || id === undefined) return
      pending = true
      clearTimeout(timer)
      setIssue(null)
      setChecking(true)
      try {
        const result = await invoke("netease_qr_check", { id })
        if (!active) return
        if (result?.state === "authorized" && result.auth?.logged_in === true) {
          stop()
          onLogin(result.auth)
          return
        }
        if (result?.state !== "waiting" && result?.state !== "scanned") throw new Error("NETEASE_RESPONSE")
        setScanned(result.state === "scanned")
        // Schedule only after a successful reply. A challenge, a network
        // failure or an unexpected code requires an explicit user action.
        timer = setTimeout(check, 3000)
      } catch (error) {
        fail(error, "qr_check")
      } finally {
        pending = false
        if (active) setChecking(false)
      }
    }
    const start = async () => {
      try {
        const result = await invoke("netease_qr_start")
        if (!Number.isInteger(result?.id)) throw new Error("NETEASE_RESPONSE")
        id = result.id
        if (!active) return cancel(id)
        if (
          typeof result.image !== "string" ||
          !result.image.startsWith("data:image/png;base64,iVBOR") ||
          !Number.isInteger(result.expires_in_ms) ||
          result.expires_in_ms < 1 ||
          result.expires_in_ms > 180000
        )
          throw new Error("NETEASE_RESPONSE")
        setImage(result.image)
        resume.current = check
        expiry = setTimeout(() => fail("NETEASE_QR_EXPIRED", "qr_check"), result.expires_in_ms)
        timer = setTimeout(check, 3000)
      } catch (error) {
        fail(error, "qr_key")
      }
    }
    // Avoid starting two logins during the StrictMode setup/cleanup cycle.
    timer = setTimeout(start, 0)
    return () => {
      if (active) stop()
    }
  }, [onLogin])

  const refresh = (
    <Button type="button" onClick={onRefresh} disabled={disabled || checking} className="h-8 text-xs px-3">
      <RefreshCw size={14} />
      {t("authQrRefresh")}
    </Button>
  )
  const panel = image && (
    <div className="flex items-center gap-5">
      <img
        className="size-44 bg-white [image-rendering:pixelated] shrink-0"
        alt={t("authLoginQr")}
        src={image}
        draggable={false}
      />
      <div className="flex flex-col gap-2 items-start">
        <div className="flex items-center gap-2 font-semibold" role="status">
          <ScanLine size={17} className="shrink-0" />
          {t(scanned ? "authScanned" : "authQrScan")}
        </div>
        <p className="text-xs text-secondary">{t("authMobilePrivate")}</p>
        {issue?.code === "NETEASE_VERIFICATION_REQUIRED" && (
          <p className="text-xs text-amber-200">{t("authQrPaused")}</p>
        )}
        <div className="flex flex-wrap gap-2 mt-1">
          {issue && (
            <Button
              type="button"
              onClick={() => resume.current?.()}
              disabled={disabled || checking}
              className="h-8 text-xs px-3"
            >
              {t("authQrResume")}
            </Button>
          )}
          {refresh}
        </div>
      </div>
    </div>
  )

  if (issue) {
    const retry = image ? () => resume.current?.() : onRefresh
    return (
      <AuthProblem
        issue={issue}
        disabled={disabled}
        run={run}
        onVerified={retry}
        onRetry={issue.code === "NETEASE_VERIFICATION_REQUIRED" ? retry : undefined}
      >
        {panel || <div>{refresh}</div>}
      </AuthProblem>
    )
  }
  return (
    panel || (
      <div role="status" className="h-44 flex-center gap-2 text-sm">
        <LoaderCircle size={18} className="animate-spin" />
        {t("authQrLoading")}
      </div>
    )
  )
}
