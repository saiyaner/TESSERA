import { useState, type FormEvent } from "react";
import { ArrowLeft, ArrowRight, Box, MailCheck } from "lucide-react";
import { apiClient, ApiClientError } from "../../api/client";
import { GhostButton, PrimaryButton } from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

/** Password reset request screen (`AUDIT-P2-24`). */
export function ForgotPasswordPage() {
  const [email, setEmail] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [successMsg, setSuccessMsg] = useState<string | null>(null);
  const [retryable, setRetryable] = useState(false);

  const submitResetRequest = async () => {
    if (submitting) return;
    setErrorMsg(null);
    setSuccessMsg(null);
    setRetryable(false);
    const trimmed = email.trim();
    if (!EMAIL_RE.test(trimmed)) {
      setErrorMsg("Masukkan alamat email yang valid.");
      return;
    }
    setSubmitting(true);
    try {
      const res = await apiClient.requestPasswordReset(trimmed);
      setSuccessMsg(
        res.message ||
          "Jika email terdaftar, tautan reset password telah dikirim. Periksa kotak masuk Anda."
      );
    } catch (err) {
      setRetryable(true);
      setErrorMsg(
        err instanceof ApiClientError && err.isNetworkError
          ? "sync-server tidak terjangkau. Coba lagi saat koneksi aktif."
          : err instanceof Error
            ? err.message
            : "Gagal mengirim permintaan reset password."
      );
    } finally {
      setSubmitting(false);
    }
  };

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    void submitResetRequest();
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
        <form
          onSubmit={handleSubmit}
          aria-busy={submitting}
          className="w-full max-w-md space-y-4 rounded-[6px] border border-[#242429] bg-[#161619] p-6"
          noValidate
        >
          <div>
            <div className="font-telemetry text-label tracking-[0.06em] text-[#F2542D] uppercase">
              ACCOUNT RECOVERY
            </div>
            <h1 className="mt-1 text-heading font-semibold tracking-[-0.02em]">
              Reset Password TESSERA
            </h1>
            <p className="mt-1 text-label text-[#9898A0]">
              Masukkan email akun Anda. Server akan membuat token reset satu-kali pakai yang
              berlaku terbatas.
            </p>
          </div>

          {errorMsg ? (
            <div
              role="alert"
              className="flex flex-wrap items-center justify-between gap-2 rounded-[4px] border border-[#F87171]/40 bg-[#111113] px-3 py-2 font-telemetry text-label text-[#F87171]"
            >
              <span className="min-w-0 flex-1 break-words">{errorMsg}</span>
              {retryable ? (
                <GhostButton
                  type="button"
                  disabled={submitting}
                  onClick={() => void submitResetRequest()}
                  className="h-[28px] px-2 text-label"
                >
                  Coba Lagi
                </GhostButton>
              ) : null}
            </div>
          ) : null}
          {successMsg ? (
            <div
              role="status"
              className="flex items-start gap-2 rounded-[4px] border border-[#34D399]/40 bg-[#111113] px-3 py-2 text-label text-[#34D399]"
            >
              <MailCheck className="mt-0.5 h-4 w-4 shrink-0" />
              <span>{successMsg}</span>
            </div>
          ) : null}

          <label className="grid gap-1 text-label text-[#9898A0]">
            Work Email
            <input
              type="email"
              autoComplete="email"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder="nama@studio.com"
              className="h-[38px] rounded-[4px] border border-[#242429] bg-[#111113] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D]"
            />
          </label>

          <PrimaryButton type="submit" disabled={submitting} className="h-[40px] w-full text-body">
            {submitting ? "Mengirim..." : retryable ? "Kirim Ulang Tautan Reset" : "Kirim Tautan Reset Password"}
            <ArrowRight className="h-3.5 w-3.5" />
          </PrimaryButton>

          <div className="text-center text-label text-[#9898A0]">
            Sudah punya tautan reset?{" "}
            <button
              type="button"
              onClick={() => navigateTo("/reset-password")}
              className="font-medium text-[#EDEDEC] underline hover:text-[#F2542D]"
            >
              Lanjutkan reset
            </button>
          </div>
          <div className="text-center">
            <GhostButton
              type="button"
              onClick={() => navigateTo("/login")}
              className="h-[36px] w-full justify-center"
            >
              Kembali ke Login
            </GhostButton>
          </div>
        </form>
      </main>
    </div>
  );
}
