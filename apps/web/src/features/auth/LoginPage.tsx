import { useState, type FormEvent } from "react";
import { ArrowLeft, ArrowRight, Box, KeyRound, ShieldCheck, Sparkles } from "lucide-react";
import { GhostButton, PrimaryButton, StatusDot } from "../../components/ui";
import { getQueryParam, navigateTo, sanitizeNextPath } from "../../router/useAppRouter";
import { isSandboxEnabled } from "../../sandbox/runtime";
import { useAuthStore } from "../../store/useAuthStore";

export function LoginPage() {
  const loginAccountAsync = useAuthStore((s) => s.loginAccountAsync);
  const enterDemoSandbox = useAuthStore((s) => s.enterDemoSandbox);
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [totp, setTotp] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [sandboxLoading, setSandboxLoading] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const sandboxAvailable = isSandboxEnabled();

  const destination = () => sanitizeNextPath(getQueryParam("next"));

  const submitLogin = async () => {
    if (submitting) return;
    setSubmitting(true);
    setErrorMsg(null);
    try {
      const err = await loginAccountAsync(email, password, totp);
      if (err) {
        setErrorMsg(err);
        return;
      }
      setErrorMsg(null);
      navigateTo(destination(), true);
    } catch {
      setErrorMsg("Gagal menghubungi server autentikasi. Coba lagi.");
    } finally {
      setSubmitting(false);
    }
  };

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    void submitLogin();
  };

  const handleSandboxPreview = async () => {
    if (sandboxLoading) return;
    setSandboxLoading(true);
    setErrorMsg(null);
    try {
      await enterDemoSandbox();
      if (!useAuthStore.getState().isDemoSandbox) {
        setErrorMsg("UI Sandbox Mode tidak tersedia pada build ini.");
        return;
      }
      navigateTo(destination(), true);
    } catch {
      setErrorMsg("Gagal memuat UI Sandbox Mode. Coba lagi.");
    } finally {
      setSandboxLoading(false);
    }
  };

  return (
    <div className="flex min-h-screen flex-col bg-[#111113] text-[#EDEDEC]">
      {/* Top Minimal Header */}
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

        <GhostButton onClick={() => navigateTo("/register")}>Create Account</GhostButton>
      </header>

      {/* Split Architectural Login Layout */}
      <main className="grid flex-1 grid-cols-1 divide-y divide-[#242429] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
        {/* Left Studio Security Info */}
        <div className="flex flex-col justify-between bg-[#161619] p-8 sm:p-12 lg:col-span-5">
          <div>
            <div className="font-telemetry text-label tracking-[0.06em] text-[#F2542D] uppercase">
              SIGN IN &bull; TESSERA STUDIO
            </div>
            <h1 className="mt-3 text-[26px] leading-tight font-semibold tracking-[-0.02em] text-[#EDEDEC]">
              Masuk ke Workspace 3D Anda
            </h1>
            <p className="mt-3 text-body leading-relaxed text-[#9898A0]">
              Akses katalog scene 3D, editor kolaboratif real-time, pipeline audit Rust WASM, dan
              persetujuan rilis 6-Gate milik organisasi Anda.
            </p>
          </div>

          <div className="my-8 space-y-3 border border-[#242429] bg-[#111113] p-4 font-telemetry text-label">
            <div className="flex items-center justify-between border-b border-[#242429] pb-2">
              <span className="text-[#9898A0]">SESSION SECURITY</span>
              <StatusDot tone="cyan" label="ED25519 + TOTP MFA" />
            </div>
            <div className="space-y-1 text-[#9898A0]">
              <div>auth_kdf = Argon2id (64 MiB, 3 iter)</div>
              <div>tenant_guard = PostgreSQL FORCE RLS</div>
              <div>credential_storage = Zero Client Secrets</div>
            </div>
          </div>

          <div className="text-label text-[#9898A0]">
            Belum punya workspace?{" "}
            <button
              type="button"
              onClick={() => navigateTo("/register")}
              className="text-[#EDEDEC] underline hover:text-[#F2542D]"
            >
              Daftar gratis sekarang
            </button>
          </div>
        </div>

        {/* Right Login Form */}
        <div className="flex items-center justify-center p-6 sm:p-12 lg:col-span-7">
          <form onSubmit={handleSubmit} aria-busy={submitting} className="w-full max-w-md space-y-4">
            <div>
              <h2 className="text-heading font-semibold tracking-[-0.02em] text-[#EDEDEC]">
                Sign In to TESSERA
              </h2>
              <p className="mt-1 text-label text-[#9898A0]">
                {sandboxAvailable
                  ? "Masuk menggunakan akun terverifikasi server Anda atau buka pratinjau UI Sandbox terisolasi."
                  : "Masuk menggunakan akun yang terverifikasi oleh sync-server."}
              </p>
            </div>

            {errorMsg ? (
              <div
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 rounded-[4px] border border-[#F87171]/40 bg-[#161619] px-3 py-2 font-telemetry text-label text-[#F87171]"
              >
                <span className="min-w-0 flex-1 break-words">{errorMsg}</span>
                <GhostButton
                  type="button"
                  disabled={submitting}
                  onClick={() => void submitLogin()}
                  className="h-[28px] px-2 text-label"
                >
                  Coba Lagi
                </GhostButton>
              </div>
            ) : null}

            <label className="grid gap-1 text-label text-[#9898A0]">
              Work Email
              <input
                type="email"
                required
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="nama@studio.com"
                className="h-[38px] rounded-[4px] border border-[#242429] bg-[#161619] px-3 text-body text-[#EDEDEC] outline-none focus:border-[#F2542D]"
              />
            </label>

            <label className="grid gap-1 text-label text-[#9898A0]">
              <span className="flex items-center justify-between">
                Password
                <button
                  type="button"
                  onClick={() => navigateTo("/forgot-password")}
                  className="font-medium text-[#9898A0] underline hover:text-[#F2542D]"
                >
                  Lupa password?
                </button>
              </span>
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
              <span className="inline-flex items-center gap-1.5">
                <KeyRound className="h-3.5 w-3.5 text-[#F2542D]" />
                6-Digit TOTP MFA Code (optional if MFA off)
              </span>
              <input
                maxLength={6}
                value={totp}
                onChange={(e) => setTotp(e.target.value)}
                placeholder="000000"
                className="h-[38px] w-44 rounded-[4px] border border-[#323238] bg-[#161619] px-3 font-telemetry text-[15px] tracking-[0.25em] text-[#EDEDEC] outline-none focus:border-[#F2542D]"
              />
            </label>

            <div className="flex flex-col gap-2.5 pt-2">
              <PrimaryButton type="submit" disabled={submitting} className="h-[40px] w-full text-body">
                <ShieldCheck className="h-4 w-4" />
                {submitting ? "Signing In..." : "Sign In to Dashboard"}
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
            </div>

            <div className="border-t border-[#242429] pt-4 text-center text-label text-[#9898A0]">
              Belum punya akun TESSERA?{" "}
              <button
                type="button"
                onClick={() => navigateTo("/register")}
                className="font-medium text-[#EDEDEC] underline hover:text-[#F2542D]"
              >
                Daftar akun baru &rarr;
              </button>
            </div>
          </form>
        </div>
      </main>
    </div>
  );
}
