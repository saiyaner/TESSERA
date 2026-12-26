import { useState, type FormEvent } from "react";
import { ArrowLeft, ArrowRight, Box, Building2, ShieldCheck, Sparkles, UserPlus } from "lucide-react";
import { GhostButton, PrimaryButton, StatusDot } from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";
import { isSandboxEnabled } from "../../sandbox/runtime";
import { useAuthStore } from "../../store/useAuthStore";

export function RegisterPage() {
  const registerAccountAsync = useAuthStore((s) => s.registerAccountAsync);
  const enterDemoSandbox = useAuthStore((s) => s.enterDemoSandbox);
  const [displayName, setDisplayName] = useState("");
  const [email, setEmail] = useState("");
  const [orgName, setOrgName] = useState("");
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [enableMfa, setEnableMfa] = useState(true);
  const [submitting, setSubmitting] = useState(false);
  const [sandboxLoading, setSandboxLoading] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [retryable, setRetryable] = useState(false);
  const sandboxAvailable = isSandboxEnabled();

  const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

  const submitRegistration = async () => {
    if (submitting) return;
    setErrorMsg(null);
    setRetryable(false);
    if (password.length < 8) {
      setErrorMsg("Password minimal 8 karakter.");
      return;
    }
    if (password !== confirmPassword) {
      setErrorMsg("Konfirmasi password tidak cocok.");
      return;
    }
    if (!EMAIL_RE.test(email.trim())) {
      setErrorMsg("Masukkan alamat email yang valid.");
      return;
    }
    if (displayName.trim().length < 2) {
      setErrorMsg("Nama lengkap minimal 2 karakter.");
      return;
    }
    if (orgName.trim().length < 2) {
      setErrorMsg("Nama organisasi minimal 2 karakter.");
      return;
    }
    setSubmitting(true);
    try {
      const err = await registerAccountAsync({
        displayName,
        email,
        password,
        orgName,
        enableMfa,
      });
      if (err) {
        setErrorMsg(err);
        setRetryable(true);
        return;
      }
      setErrorMsg(null);
      navigateTo("/dashboard", true);
    } catch {
      setErrorMsg("Gagal mendaftarkan akun. Periksa koneksi lalu coba lagi.");
      setRetryable(true);
    } finally {
      setSubmitting(false);
    }
  };

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    void submitRegistration();
  };

  const handleSandboxPreview = async () => {
    if (sandboxLoading) return;
    setSandboxLoading(true);
    setErrorMsg(null);
    setRetryable(false);
    try {
      await enterDemoSandbox();
      if (!useAuthStore.getState().isDemoSandbox) {
        setErrorMsg("UI Sandbox Mode tidak tersedia pada build ini.");
        return;
      }
      navigateTo("/dashboard", true);
    } catch {
      setErrorMsg("Gagal memuat UI Sandbox Mode. Coba lagi.");
    } finally {
      setSandboxLoading(false);
    }
  };

  return (
    <div className="flex min-h-screen flex-col bg-[#111113] text-[#EDEDEC]">
      {/* Minimal Header */}
      <header className="flex h-[56px] items-center justify-between border-b border-[#242429] bg-[#161619] px-4 sm:px-6">
        <button
          type="button"
          onClick={() => navigateTo("/")}
          className="inline-flex items-center gap-2 text-label text-[#9898A0] transition-colors hover:text-[#EDEDEC]"
        >
          <ArrowLeft className="h-3.5 w-3.5" />
          Back to TESSERA
        </button>

        <button
          type="button"
          onClick={() => navigateTo("/")}
          className="flex items-center gap-2"
        >
          <span className="flex h-6 w-6 items-center justify-center rounded-[4px] bg-[#F2542D] text-[#111113]">
            <Box className="h-3.5 w-3.5" />
          </span>
          <span className="text-body font-semibold tracking-[-0.02em]">TESSERA</span>
        </button>

        <GhostButton onClick={() => navigateTo("/login")}>Sign In</GhostButton>
      </header>

      <main className="grid flex-1 grid-cols-1 divide-y divide-[#242429] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        {/* Left Provisioning Info */}
        <div className="flex flex-col justify-between bg-[#161619] p-8 sm:p-12 lg:col-span-5">
          <div>
            <div className="font-telemetry text-label tracking-[0.06em] text-[#F2542D] uppercase">
              CREATE ACCOUNT &bull; STUDIO PROVISIONING
            </div>
            <h1 className="mt-3 text-[26px] leading-tight font-semibold tracking-[-0.02em] text-[#EDEDEC]">
              Buat Akun &amp; Workspace 3D Studio Anda
            </h1>
            <p className="mt-3 text-body leading-relaxed text-[#9898A0]">
              Dalam hitungan detik, TESSERA akan menyiapkan tenant organisasi terisolasi, kuota
              penyimpanan S3, dan starter 3D scene siap edit di browser.
            </p>
          </div>

          <div className="my-8 space-y-3 border border-[#242429] bg-[#111113] p-4">
            <div className="flex items-center justify-between border-b border-[#242429] pb-2 font-telemetry text-label">
              <span className="text-[#9898A0]">INCLUDED ON SIGN UP</span>
              <StatusDot tone="cyan" label="STARTER WORKSPACE" />
            </div>
            <ul className="space-y-2 text-label text-[#9898A0]">
              <li className="flex items-center gap-2">
                <Building2 className="h-3.5 w-3.5 text-[#F2542D]" />
                Isolated Multi-Tenant Organization &amp; 100 GB S3 Quota
              </li>
              <li className="flex items-center gap-2">
                <ShieldCheck className="h-3.5 w-3.5 text-[#F2542D]" />
                ORG_OWNER role dengan izin 6-Gate Release Sign-Off
              </li>
              <li className="flex items-center gap-2">
                <Box className="h-3.5 w-3.5 text-[#22D3EE]" />
                Starter 3D Scene &amp; Main Branch langsung siap dibuka
              </li>
            </ul>
          </div>

          <div className="text-label text-[#9898A0]">
            Sudah punya akun?{" "}
            <button
              type="button"
              onClick={() => navigateTo("/login")}
              className="text-[#EDEDEC] underline hover:text-[#F2542D]"
            >
              Masuk di sini
            </button>
          </div>
        </div>

        {/* Right Registration Form */}
        <div className="flex items-center justify-center p-6 sm:p-12 lg:col-span-7">
          <form onSubmit={handleSubmit} aria-busy={submitting} className="w-full max-w-md space-y-3.5">
            <div>
              <h2 className="text-heading font-semibold tracking-[-0.02em] text-[#EDEDEC]">
                Register Studio Account
              </h2>
              <p className="mt-1 text-label text-[#9898A0]">
                Lengkapi data berikut untuk langsung masuk ke dashboard workspace Anda.
              </p>
            </div>

            {errorMsg ? (
              <div
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 rounded-[4px] border border-[#F87171]/40 bg-[#161619] px-3 py-2 font-telemetry text-label text-[#F87171]"
              >
                <span className="min-w-0 flex-1 break-words">{errorMsg}</span>
                {retryable ? (
                  <GhostButton
                    type="button"
                    disabled={submitting}
                    onClick={() => void submitRegistration()}
                    className="h-[28px] px-2 text-label"
                  >
                    Coba Lagi
                  </GhostButton>
                ) : null}
              </div>
            ) : null}

            <label className="grid gap-1 text-label text-[#9898A0]">
              Full Name
              <input
                required
                value={displayName}
                onChange={(e) => setDisplayName(e.target.value)}
                placeholder="Budi Santoso"
                className="h-[38px] rounded-[4px] border border-[#242429] bg-[#161619] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D]"
              />
            </label>

            <label className="grid gap-1 text-label text-[#9898A0]">
              Work Email
              <input
                type="email"
                required
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="budi@nusantara3d.studio"
                className="h-[38px] rounded-[4px] border border-[#242429] bg-[#161619] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D]"
              />
            </label>

            <label className="grid gap-1 text-label text-[#9898A0]">
              Organization / Studio Name
              <input
                required
                value={orgName}
                onChange={(e) => setOrgName(e.target.value)}
                placeholder="Nusantara 3D Lab"
                className="h-[38px] rounded-[4px] border border-[#242429] bg-[#161619] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D]"
              />
            </label>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <label className="grid gap-1 text-label text-[#9898A0]">
                Password (min 8 chars)
                <input
                  type="password"
                  required
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  placeholder="••••••••"
                  className="h-[38px] rounded-[4px] border border-[#242429] bg-[#161619] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D]"
                />
              </label>
              <label className="grid gap-1 text-label text-[#9898A0]">
                Confirm Password
                <input
                  type="password"
                  required
                  value={confirmPassword}
                  onChange={(e) => setConfirmPassword(e.target.value)}
                  placeholder="••••••••"
                  className="h-[38px] rounded-[4px] border border-[#242429] bg-[#161619] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D]"
                />
              </label>
            </div>

            <label className="flex cursor-pointer items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619] px-3 py-2 text-label text-[#9898A0]">
              <input
                type="checkbox"
                checked={enableMfa}
                onChange={(e) => setEnableMfa(e.target.checked)}
                className="accent-[#F2542D]"
              />
              <span>Aktifkan proteksi TOTP MFA untuk persetujuan rilis (Disarankan)</span>
            </label>

            <PrimaryButton type="submit" disabled={submitting} className="mt-1 h-[40px] w-full text-body">
              <UserPlus className="h-4 w-4" />
              {submitting ? "Provisioning Workspace..." : "Create Account & Open Dashboard"}
              <ArrowRight className="h-3.5 w-3.5" />
            </PrimaryButton>

            {sandboxAvailable ? (
              <GhostButton
                type="button"
                disabled={sandboxLoading}
                onClick={() => void handleSandboxPreview()}
                className="h-[38px] w-full justify-center"
              >
                <Sparkles className="h-3.5 w-3.5 text-[#F2542D]" />
                {sandboxLoading
                  ? "Memuat Sandbox..."
                  : "Enter UI Sandbox Mode (Offline Preview)"}
              </GhostButton>
            ) : null}

            <div className="border-t border-[#242429] pt-4 text-center text-label text-[#9898A0]">
              Sudah punya akun?{" "}
              <button
                type="button"
                onClick={() => navigateTo("/login")}
                className="font-medium text-[#EDEDEC] underline hover:text-[#F2542D]"
              >
                Masuk ke TESSERA &rarr;
              </button>
            </div>
          </form>
        </div>
      </main>
    </div>
  );
}
