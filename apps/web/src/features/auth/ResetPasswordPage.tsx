import { useEffect, useState, type FormEvent } from "react";
import { ArrowLeft, ArrowRight, Box, ShieldCheck } from "lucide-react";
import { apiClient, ApiClientError } from "../../api/client";
import { GhostButton, PrimaryButton, StatusDot } from "../../components/ui";
import { getQueryParam, navigateTo } from "../../router/useAppRouter";

function validatePassword(password: string): string | null {
  if (password.length < 8) return "Password baru minimal 8 karakter.";
  if (password.length > 256) return "Password maksimal 256 karakter.";
  return null;
}

/** Password reset completion screen (`/reset-password/:token`, `AUDIT-P2-24`). */
type ResetTokenState = "checking" | "valid" | "invalid" | "network_error";

export function ResetPasswordPage({ token: routeToken }: { token: string }) {
  const token = (routeToken || getQueryParam("token") || "").trim();
  const [tokenState, setTokenState] = useState<ResetTokenState>(
    token ? "checking" : "invalid"
  );
  const [tokenMsg, setTokenMsg] = useState<string | null>(
    token ? null : "Token reset password tidak ditemukan pada tautan."
  );
  const [verifyNonce, setVerifyNonce] = useState(0);
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [errorRetryable, setErrorRetryable] = useState(false);
  const [success, setSuccess] = useState(false);

  useEffect(() => {
    if (!token) return;
    let cancelled = false;
    setTokenState("checking");
    setTokenMsg(null);
    void apiClient
      .verifyPasswordReset(token)
      .then((res) => {
        if (cancelled) return;
        setTokenState("valid");
        setTokenMsg(`Token valid selama ${res.valid_for_seconds} detik.`);
      })
      .catch((err) => {
        if (cancelled) return;
        if (err instanceof ApiClientError && err.isNetworkError) {
          setTokenState("network_error");
          setTokenMsg(
            "sync-server tidak terjangkau untuk memverifikasi token. Periksa koneksi lalu coba lagi."
          );
          return;
        }
        setTokenState("invalid");
        setTokenMsg(
          err instanceof Error
            ? err.message
            : "Token reset password tidak valid atau kedaluwarsa."
        );
      });
    return () => {
      cancelled = true;
    };
  }, [token, verifyNonce]);

  const submitNewPassword = async () => {
    if (submitting) return;
    setErrorMsg(null);
    setErrorRetryable(false);
    if (!token) {
      setErrorMsg("Token reset password tidak ditemukan.");
      return;
    }
    const pwErr = validatePassword(password);
    if (pwErr) {
      setErrorMsg(pwErr);
      return;
    }
    if (password !== confirmPassword) {
      setErrorMsg("Konfirmasi password tidak cocok.");
      return;
    }
    setSubmitting(true);
    try {
      await apiClient.completePasswordReset(token, password);
      setSuccess(true);
      setPassword("");
      setConfirmPassword("");
    } catch (err) {
      setErrorRetryable(true);
      setErrorMsg(
        err instanceof ApiClientError && err.isNetworkError
          ? "sync-server tidak terjangkau. Coba lagi saat koneksi aktif."
          : err instanceof Error
            ? err.message
            : "Gagal menyimpan password baru."
      );
    } finally {
      setSubmitting(false);
    }
  };

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    void submitNewPassword();
  };

  return (
    <div className="flex min-h-screen flex-col bg-[#111113] text-[#EDEDEC]">
      <header className="flex h-[56px] items-center justify-between border-b border-[#242429] bg-[#161619] px-4 sm:px-6">
        <button
          type="button"
          onClick={() => navigateTo("/login")}
          className="inline-flex items-center gap-2 text-label text-[#9898A0] transition-colors hover:text-[#EDEDEC]"
        >
          <ArrowLeft className="h-3.5 w-3.5" />
          Back to Sign In
        </button>
        <button type="button" onClick={() => navigateTo("/")} className="flex items-center gap-2">
          <span className="flex h-6 w-6 items-center justify-center rounded-[4px] bg-[#F2542D] text-[#111113]">
            <Box className="h-3.5 w-3.5" />
          </span>
          <span className="text-body font-semibold tracking-[-0.02em]">TESSERA</span>
        </button>
        <span className="w-[88px]" />
      </header>

      <main className="flex flex-1 items-center justify-center p-6">
        <div className="w-full max-w-md space-y-4 rounded-[6px] border border-[#242429] bg-[#161619] p-6">
          <div>
            <div className="font-telemetry text-label tracking-[0.06em] text-[#F2542D] uppercase">
              ACCOUNT RECOVERY
            </div>
            <h1 className="mt-1 text-heading font-semibold tracking-[-0.02em]">
              Buat Password Baru
            </h1>
            <div className="mt-2">
              <StatusDot
                tone={
                  tokenState === "valid"
                    ? "sage"
                    : tokenState === "checking" || tokenState === "network_error"
                      ? "ochre"
                      : "crimson"
                }
                label={
                  tokenState === "valid"
                    ? "TOKEN VALID"
                    : tokenState === "checking"
                      ? "MEMVERIFIKASI TOKEN..."
                      : tokenState === "network_error"
                        ? "SERVER TIDAK TERJANGKAU"
                        : "TOKEN INVALID"
                }
              />
            </div>
          </div>

          {tokenMsg ? (
            <div
              role="status"
              className={`rounded-[4px] border px-3 py-2 font-telemetry text-label ${
                tokenState === "invalid"
                  ? "border-[#F87171]/40 text-[#F87171]"
                  : tokenState === "network_error"
                    ? "border-[#FBBF24]/40 text-[#FBBF24]"
                    : "border-[#242429] text-[#9898A0]"
              }`}
            >
              {tokenMsg}
            </div>
          ) : null}

          {success ? (
            <div className="space-y-3">
              <div
                role="status"
                className="rounded-[4px] border border-[#34D399]/40 bg-[#111113] px-3 py-2 text-label text-[#34D399]"
              >
                Password berhasil diperbarui. Semua sesi aktif telah dicabut; silakan masuk kembali.
              </div>
              <PrimaryButton
                type="button"
                className="h-[40px] w-full text-body"
                onClick={() => navigateTo("/login", true)}
              >
                Kembali ke Login
                <ArrowRight className="h-3.5 w-3.5" />
              </PrimaryButton>
            </div>
          ) : (
            <form onSubmit={handleSubmit} aria-busy={submitting} className="space-y-4" noValidate>
              {errorMsg ? (
                <div
                  role="alert"
                  className="flex flex-wrap items-center justify-between gap-2 rounded-[4px] border border-[#F87171]/40 bg-[#111113] px-3 py-2 font-telemetry text-label text-[#F87171]"
                >
                  <span className="min-w-0 flex-1 break-words">{errorMsg}</span>
                  {errorRetryable ? (
                    <GhostButton
                      type="button"
                      disabled={submitting}
                      onClick={() => void submitNewPassword()}
                      className="h-[28px] px-2 text-label"
                    >
                      Coba Lagi
                    </GhostButton>
                  ) : null}
                </div>
              ) : null}
              {tokenState === "invalid" || tokenState === "network_error" ? (
                <>
                  {tokenState === "network_error" ? (
                    <GhostButton
                      type="button"
                      className="h-[38px] w-full justify-center"
                      onClick={() => setVerifyNonce((n) => n + 1)}
                    >
                      Coba Verifikasi Token Lagi
                    </GhostButton>
                  ) : null}
                  <GhostButton
                    type="button"
                    className="h-[38px] w-full justify-center"
                    onClick={() => navigateTo("/forgot-password")}
                  >
                    Minta Tautan Reset Baru
                  </GhostButton>
                </>
              ) : (
                <>
                  <label className="grid gap-1 text-label text-[#9898A0]">
                    Password Baru (min 8 karakter)
                    <input
                      type="password"
                      autoComplete="new-password"
                      value={password}
                      disabled={tokenState === "checking"}
                      onChange={(e) => setPassword(e.target.value)}
                      className="h-[38px] rounded-[4px] border border-[#242429] bg-[#111113] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D] disabled:cursor-not-allowed disabled:opacity-50"
                    />
                  </label>
                  <label className="grid gap-1 text-label text-[#9898A0]">
                    Konfirmasi Password Baru
                    <input
                      type="password"
                      autoComplete="new-password"
                      value={confirmPassword}
                      disabled={tokenState === "checking"}
                      onChange={(e) => setConfirmPassword(e.target.value)}
                      className="h-[38px] rounded-[4px] border border-[#242429] bg-[#111113] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D] disabled:cursor-not-allowed disabled:opacity-50"
                    />
                  </label>
                  <PrimaryButton
                    type="submit"
                    disabled={submitting || tokenState !== "valid"}
                    className="h-[40px] w-full text-body"
                  >
                    <ShieldCheck className="h-4 w-4" />
                    {tokenState === "checking"
                      ? "Memverifikasi Token..."
                      : submitting
                        ? "Menyimpan Password..."
                        : "Simpan Password Baru"}
                  </PrimaryButton>
                </>
              )}
            </form>
          )}
        </div>
      </main>
    </div>
  );
}
