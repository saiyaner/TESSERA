import { Suspense, lazy, useState } from "react";
import {
  ArrowRight,
  Box,
  Cpu,
  Eye,
  GitBranch,
  Layers,
  Lock,
  ShieldCheck,
  Sparkles,
  Users,
  Workflow,
} from "lucide-react";
import { GhostButton, PrimaryButton, StatusDot } from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";
import { useStudioStore, type ShadingMode } from "../../store/useStudioStore";

const ViewportCanvas = lazy(() =>
  import("../studio/ViewportCanvas").then((m) => ({ default: m.ViewportCanvas }))
);

const WORKFLOW_STEPS = [
  {
    id: "01",
    title: "Create Workspace & Technical Budget",
    badge: "BUDGET GATE",
    summary:
      "Provision multi-tenant 3D workspaces with hard polygon, VRAM, draw-call, and texture resolution limits enforced from day one.",
    metrics: ["PostgreSQL 16+ FORCE RLS (22 tables)", "4 Hard Budget Limits per Scene", "Org S3 Quota Metering"],
    ctaLabel: "Create Workspace",
    target: "/register",
  },
  {
    id: "02",
    title: "Rust WASM Pre-Flight & S3 Multipart",
    badge: "CLIENT WASM",
    summary:
      "Audit `.glb` and `.gltf` binaries inside a browser Web Worker before upload — computing triangle counts, VRAM heuristics, and full-object SHA-256.",
    metrics: ["Zero-Server-Cost Pre-Flight Audit", "Adaptive MESHOPT / DRACO + KTX2", "Streaming Full-Object SHA-256"],
    ctaLabel: "Try Upload Pipeline",
    target: "/login?next=%2Fdashboard%2Fupload",
  },
  {
    id: "03",
    title: "Co-Edit & Review Live in 3D Studio",
    badge: "REAL-TIME CRDT",
    summary:
      "Collaborate like Figma in 3D: live 60Hz raycast cursors, exact-match distributed node locking with fencing tokens, spatial pins, and offline IndexedDB sync.",
    metrics: ["Yrs CRDT + 34-Byte WS Binary Frames", "Exact Fencing Token Lock Guard", "Ray-Anchored Spatial Pins"],
    ctaLabel: "Open 3D Studio",
    target: "/login",
  },
  {
    id: "04",
    title: "3-Way Branch Merge & 6-Gate Sign-Off",
    badge: "WORM AUDIT",
    summary:
      "Branch scenes like Git, resolve transform/material conflicts visually side-by-side, pass 6 automated release gates with TOTP MFA, and lock releases forever.",
    metrics: ["Side-by-Side Split 3D Diff", "Bounded +25% Admin Override", "SHA-256 Hash Chain + WORM Merkle"],
    ctaLabel: "Inspect Governance",
    target: "/login?next=%2Fdashboard%2Freleases",
  },
] as const;

const CAPABILITIES = [
  {
    icon: Users,
    tag: "MULTIPLAYER 3D",
    title: "Figma-Speed 3D Collaboration",
    body: "Work together inside one shared 3D canvas with 60Hz spatial cursors, exact-match distributed node locks, and durable Yrs CRDT replay.",
  },
  {
    icon: Cpu,
    tag: "RUST WASM WORKER",
    title: "Pre-Flight glTF / GLB Auditor",
    body: "Catch polygon explosions, external URI leaks, and decompression bombs directly in the browser via Rust WebAssembly before bytes hit object storage.",
  },
  {
    icon: GitBranch,
    tag: "SEMANTIC BRANCHING",
    title: "3-Way 3D Merge Resolver",
    body: "Fork experimental variants, scrub CRDT snapshots over time, and resolve transform, material, or asset version conflicts in a split 3D viewport.",
  },
  {
    icon: ShieldCheck,
    tag: "ENTERPRISE GOVERNANCE",
    title: "6-Gate Release & WORM Ledger",
    body: "Every approval requires zero open BLOCKER pins, clean merges, and TOTP MFA — sealing the branch and anchoring SHA-256 audit chains to WORM storage.",
  },
] as const;

export function LandingPage() {
  const { currentUser, nodes, annotations, remoteCursors } = useStudioStore();
  const [heroShading, setHeroShading] = useState<ShadingMode>("Lit PBR");
  const [activeStepIdx, setActiveStepIdx] = useState(0);

  const activeStep = WORKFLOW_STEPS[activeStepIdx] ?? WORKFLOW_STEPS[0];

  const scrollToSection = (id: string) => {
    const el = document.getElementById(id);
    if (el) el.scrollIntoView({ behavior: "smooth" });
  };

  return (
    <div className="min-h-screen bg-[#111113] text-[#EDEDEC]">
      {/* Sticky Top Navigation */}
      <header className="sticky top-0 z-40 border-b border-[#242429] bg-[#161619]/95 backdrop-blur-md">
        <div className="mx-auto flex h-[56px] max-w-[1320px] items-center justify-between px-4 sm:px-6">
          <div className="flex items-center gap-6">
            <button
              type="button"
              onClick={() => navigateTo("/")}
              className="flex items-center gap-2 text-left"
            >
              <span className="flex h-7 w-7 items-center justify-center rounded-[4px] bg-[#F2542D] text-[#111113]">
                <Box className="h-4 w-4" />
              </span>
              <span className="text-[14px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
                TESSERA
              </span>
              <span className="hidden rounded-[4px] border border-[#242429] bg-[#111113] px-1.5 py-0.5 font-telemetry text-caption text-[#9898A0] sm:inline-block">
                v3.1 STUDIO
              </span>
            </button>

            <nav className="hidden items-center gap-1 md:flex">
              {[
                { id: "platform", label: "Platform" },
                { id: "workflow", label: "Workflow" },
                { id: "governance", label: "Governance" },
                { id: "architecture", label: "Architecture" },
              ].map((item) => (
                <button
                  key={item.id}
                  type="button"
                  onClick={() => scrollToSection(item.id)}
                  className="rounded-[4px] px-3 py-1.5 text-label text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
                >
                  {item.label}
                </button>
              ))}
              <button
                type="button"
                onClick={() =>
                  navigateTo(
                    currentUser ? "/dashboard/team" : "/login?next=%2Fdashboard%2Fteam"
                  )
                }
                className="rounded-[4px] px-3 py-1.5 text-label text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC]"
              >
                Guest Share Links
              </button>
            </nav>
          </div>

          <div className="flex items-center gap-2">
            {currentUser ? (
              <>
                <span className="hidden font-telemetry text-label text-[#9898A0] sm:inline">
                  {currentUser.displayName}
                </span>
                <PrimaryButton onClick={() => navigateTo("/dashboard")}>
                  Open Dashboard
                  <ArrowRight className="h-3.5 w-3.5" />
                </PrimaryButton>
              </>
            ) : (
              <>
                <GhostButton onClick={() => navigateTo("/login")}>Sign In</GhostButton>
                <PrimaryButton onClick={() => navigateTo("/register")}>
                  Get Started
                  <ArrowRight className="h-3.5 w-3.5" />
                </PrimaryButton>
              </>
            )}
          </div>
        </div>
      </header>

      {/* Hero Section */}
      <section className="border-b border-[#242429]">
        <div className="mx-auto grid max-w-[1320px] grid-cols-1 divide-y divide-[#242429] lg:grid-cols-12 lg:divide-x lg:divide-y-0">
          {/* Hero Left Pitch */}
          <div className="flex flex-col justify-between px-6 py-12 sm:px-10 lg:col-span-6 lg:py-16">
            <div>
              <div className="inline-flex items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619] px-2.5 py-1 font-telemetry text-label text-[#9898A0]">
                <StatusDot tone="cyan" />
                <span>ENTERPRISE 3D PRODUCTION &amp; SPATIAL GOVERNANCE</span>
              </div>

              <h1 className="mt-5 text-[34px] leading-[1.08] font-semibold tracking-[-0.03em] text-[#EDEDEC] sm:text-[44px]">
                Collaborative 3D Studio, engineered like{" "}
                <span className="text-[#F2542D]">Figma</span> for production pipelines.
              </h1>

              <p className="mt-5 max-w-xl text-[14px] leading-relaxed text-[#9898A0]">
                TESSERA menyatukan seluruh siklus produksi aset 3D dalam satu ruang kerja web:
                audit pra-unggah berbasis Rust WASM, kolaborasi viewport real-time dengan distributed
                node lock, branching &amp; 3-way semantic merge, hingga persetujuan rilis 6-Gate
                berstandar audit kriptografis WORM.
              </p>

              <div className="mt-7 flex flex-wrap items-center gap-3">
                {currentUser ? (
                  <PrimaryButton
                    onClick={() => navigateTo("/dashboard")}
                    className="h-[40px] px-5 text-body"
                  >
                    Masuk ke Dashboard Akun
                    <ArrowRight className="h-4 w-4" />
                  </PrimaryButton>
                ) : (
                  <>
                    <PrimaryButton
                      onClick={() => navigateTo("/register")}
                      className="h-[40px] px-5 text-body"
                    >
                      Daftar &amp; Buat Workspace
                      <ArrowRight className="h-4 w-4" />
                    </PrimaryButton>
                    <GhostButton
                      onClick={() => navigateTo("/login")}
                      className="h-[40px] px-4 text-body"
                    >
                      Masuk ke Akun
                    </GhostButton>
                  </>
                )}
                <GhostButton
                  onClick={() =>
                    navigateTo(
                      currentUser ? "/dashboard/team" : "/login?next=%2Fdashboard%2Fteam"
                    )
                  }
                  className="h-[40px] px-4 text-body"
                >
                  <Eye className="h-3.5 w-3.5" />
                  Guest Preview via Share Link
                </GhostButton>
              </div>
            </div>

            {/* Live Spec Telemetry Bar */}
            <div className="mt-10 grid grid-cols-2 gap-3 border-t border-[#242429] pt-6 sm:grid-cols-4">
              {[
                { k: "PROTOCOL", v: "34-Byte WS" },
                { k: "ISOLATION", v: "22x FORCE RLS" },
                { k: "PRE-FLIGHT", v: "Rust WASM" },
                { k: "RELEASE", v: "6-Gate + MFA" },
              ].map((m) => (
                <div key={m.k} className="border border-[#242429] bg-[#161619] p-2.5">
                  <div className="font-telemetry text-caption text-[#9898A0]">{m.k}</div>
                  <div className="mt-1 font-telemetry text-label font-medium text-[#EDEDEC]">
                    {m.v}
                  </div>
                </div>
              ))}
            </div>
          </div>

          {/* Hero Right: Live Interactive 3D Viewport Preview */}
          <div className="flex flex-col bg-[#161619] lg:col-span-6">
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] px-4 py-2.5">
              <div className="flex items-center gap-2 font-telemetry text-label text-[#9898A0]">
                <Layers className="h-3.5 w-3.5 text-[#F2542D]" />
                <span>INTERACTIVE 3D PREVIEW • EV-09 CHASSIS</span>
              </div>
              <div className="flex items-center gap-1">
                {(["Lit PBR", "MatCap", "Wireframe", "Normals"] as ShadingMode[]).map((mode) => (
                  <button
                    key={mode}
                    type="button"
                    onClick={() => setHeroShading(mode)}
                    className={`rounded-[4px] px-2 py-1 font-telemetry text-label transition-colors ${
                      heroShading === mode
                        ? "border border-[#F2542D] bg-[#1E1E22] text-[#EDEDEC]"
                        : "border border-transparent text-[#9898A0] hover:text-[#EDEDEC]"
                    }`}
                  >
                    {mode}
                  </button>
                ))}
              </div>
            </div>

            <div className="relative min-h-[400px] flex-1 bg-[#111113] lg:min-h-[480px]">
              <div className="absolute inset-0">
                <Suspense
                  fallback={
                    <div className="flex h-full w-full items-center justify-center bg-[#111113] font-telemetry text-label text-[#9898A0]">
                      INITIALIZING WEBGL VIEWPORT...
                    </div>
                  }
                >
                  <ViewportCanvas
                    nodes={nodes}
                    selectedNodeId="root/chassis/spoiler_rear"
                    shadingMode={heroShading}
                    activeGizmoAxis="Y"
                    remoteCursors={remoteCursors}
                    annotations={annotations}
                    activePinId="pin-02"
                    hotSwapped
                  />
                </Suspense>
              </div>
              <div className="pointer-events-none absolute right-3 bottom-3 left-3 flex flex-wrap items-center justify-between gap-2 rounded-[4px] border border-[#242429] bg-[#161619]/90 px-3 py-2 font-telemetry text-label backdrop-blur-sm">
                <span className="flex items-center gap-2 text-[#9898A0]">
                  <Lock className="h-3 w-3 text-[#22D3EE]" />
                  <span>Interactive WebGL preview • drag to orbit</span>
                </span>
                <span className="text-[#9898A0]">4 shading modes • non-persistent scene</span>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Section 1: Platform Capabilities */}
      <section id="platform" className="border-b border-[#242429]">
        <div className="mx-auto max-w-[1320px] px-6 py-14 sm:px-10">
          <div className="flex flex-wrap items-end justify-between gap-4 border-b border-[#242429] pb-6">
            <div>
              <div className="font-telemetry text-label tracking-[0.06em] text-[#F2542D] uppercase">
                01 &bull; PLATFORM OVERVIEW
              </div>
              <h2 className="mt-1.5 text-[24px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
                Dirancang untuk Tim 3D Engineering, Otomotif, &amp; Game Studio
              </h2>
            </div>
            <p className="max-w-md text-body text-[#9898A0]">
              Tidak ada lagi file `.glb` tercecer di chat atau konflik overwrite. Setiap perubahan
              tercatat, terverifikasi, dan dapat di-audit.
            </p>
          </div>

          <div className="mt-0 grid grid-cols-1 divide-y divide-[#242429] border-x border-b border-[#242429] md:grid-cols-2 md:divide-x md:divide-y-0 lg:grid-cols-4">
            {CAPABILITIES.map((cap) => {
              const Icon = cap.icon;
              return (
                <div
                  key={cap.title}
                  className="flex flex-col justify-between bg-[#161619] p-6 transition-colors hover:bg-[#1E1E22]"
                >
                  <div>
                    <div className="flex items-center justify-between">
                      <span className="font-telemetry text-caption tracking-[0.06em] text-[#9898A0]">
                        {cap.tag}
                      </span>
                      <Icon className="h-4 w-4 text-[#F2542D]" />
                    </div>
                    <h3 className="mt-4 text-[15px] font-semibold text-[#EDEDEC]">{cap.title}</h3>
                    <p className="mt-2 text-label leading-relaxed text-[#9898A0]">{cap.body}</p>
                  </div>
                  <div className="mt-6 border-t border-[#242429] pt-3">
                    <button
                      type="button"
                      onClick={() => navigateTo(currentUser ? "/dashboard" : "/register")}
                      className="inline-flex items-center gap-1.5 font-telemetry text-label text-[#EDEDEC] hover:text-[#F2542D]"
                    >
                      Explore module <ArrowRight className="h-3 w-3" />
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      </section>

      {/* Section 2: Interactive 4-Step Workflow */}
      <section id="workflow" className="border-b border-[#242429] bg-[#161619]">
        <div className="mx-auto max-w-[1320px] px-6 py-14 sm:px-10">
          <div className="flex flex-wrap items-end justify-between gap-4">
            <div>
              <div className="font-telemetry text-label tracking-[0.06em] text-[#F2542D] uppercase">
                02 &bull; FIGMA-STYLE PRODUCTION WORKFLOW
              </div>
              <h2 className="mt-1.5 text-[24px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
                Alur Kerja Terstruktur dari Upload hingga Release Lock
              </h2>
            </div>
            <div className="flex items-center gap-2 font-telemetry text-label text-[#9898A0]">
              <Workflow className="h-3.5 w-3.5 text-[#9898A0]" />
              <span>Klik setiap tahap untuk melihat detail alur</span>
            </div>
          </div>

          <div className="mt-8 grid grid-cols-1 border border-[#242429] bg-[#111113] lg:grid-cols-12">
            {/* Step Tabs */}
            <div className="divide-y divide-[#242429] border-b border-[#242429] lg:col-span-5 lg:border-r lg:border-b-0">
              {WORKFLOW_STEPS.map((step, i) => {
                const active = i === activeStepIdx;
                return (
                  <button
                    key={step.id}
                    type="button"
                    onClick={() => setActiveStepIdx(i)}
                    className={`flex w-full items-start gap-3 px-5 py-4 text-left transition-colors ${
                      active
                        ? "border-l-2 border-l-[#F2542D] bg-[#1E1E22]"
                        : "bg-[#161619] hover:bg-[#1E1E22]"
                    }`}
                  >
                    <span className="font-telemetry text-label text-[#F2542D]">{step.id}</span>
                    <div>
                      <div className="text-body font-semibold text-[#EDEDEC]">{step.title}</div>
                      <div className="mt-0.5 font-telemetry text-caption text-[#9898A0]">
                        {step.badge}
                      </div>
                    </div>
                  </button>
                );
              })}
            </div>

            {/* Active Step Detail */}
            <div className="flex flex-col justify-between p-6 sm:p-8 lg:col-span-7">
              <div>
                <div className="inline-flex items-center gap-2 rounded-[4px] border border-[#242429] bg-[#161619] px-2.5 py-1 font-telemetry text-caption text-[#22D3EE]">
                  <Sparkles className="h-3 w-3" />
                  STAGE {activeStep.id} &bull; {activeStep.badge}
                </div>
                <h3 className="mt-4 text-[20px] font-semibold text-[#EDEDEC]">
                  {activeStep.title}
                </h3>
                <p className="mt-2.5 text-body leading-relaxed text-[#9898A0]">
                  {activeStep.summary}
                </p>

                <div className="mt-6 grid grid-cols-1 gap-2 sm:grid-cols-3">
                  {activeStep.metrics.map((metric) => (
                    <div
                      key={metric}
                      className="border border-[#242429] bg-[#161619] px-3 py-2.5 font-telemetry text-label text-[#EDEDEC]"
                    >
                      {metric}
                    </div>
                  ))}
                </div>
              </div>

              <div className="mt-8 flex flex-wrap items-center gap-3 border-t border-[#242429] pt-5">
                <PrimaryButton
                  onClick={() =>
                    navigateTo(currentUser ? "/dashboard" : activeStep.target)
                  }
                >
                  {currentUser ? "Buka di Dashboard" : activeStep.ctaLabel}
                  <ArrowRight className="h-3.5 w-3.5" />
                </PrimaryButton>
                <GhostButton
                  onClick={() => navigateTo(currentUser ? "/dashboard" : "/login")}
                >
                  {currentUser ? "Buka Dashboard" : "Masuk ke Akun"}
                </GhostButton>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Section 3: Governance & Architecture Specs */}
      <section id="governance" className="border-b border-[#242429]">
        <div
          id="architecture"
          className="mx-auto max-w-[1320px] px-6 py-14 sm:px-10"
        >
          <div className="grid grid-cols-1 gap-8 lg:grid-cols-12">
            <div className="lg:col-span-5">
              <div className="font-telemetry text-label tracking-[0.06em] text-[#F2542D] uppercase">
                03 &bull; SECURITY &amp; ARCHITECTURE
              </div>
              <h2 className="mt-1.5 text-[24px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
                Dibangun dengan Rust, PostgreSQL RLS, &amp; Zero-Trust Governance
              </h2>
              <p className="mt-3 text-body leading-relaxed text-[#9898A0]">
                Backend Modular Monolith Rust (`sync-server`) dan out-of-process worker
                (`asset-worker`) menjamin isolasi multi-tenant ketat serta audit hash chain tanpa
                celah.
              </p>
              <div className="mt-6 flex flex-wrap gap-2">
                <PrimaryButton onClick={() => navigateTo(currentUser ? "/dashboard" : "/register")}>
                  Mulai Sekarang
                </PrimaryButton>
                <GhostButton onClick={() => navigateTo("/login")}>
                  Sign In
                </GhostButton>
              </div>
            </div>

            <div className="grid grid-cols-1 divide-y divide-[#242429] border border-[#242429] bg-[#161619] sm:grid-cols-2 sm:divide-x sm:divide-y-0 lg:col-span-7">
              {[
                {
                  label: "DATABASE TENANCY",
                  value: "PostgreSQL 16+ FORCE RLS",
                  desc: "Non-superuser runtime role + RESET ALL pool hygiene on 22 tenant tables.",
                },
                {
                  label: "IDENTITY & AUTH",
                  value: "Argon2id + Ed25519 + TOTP",
                  desc: "15m EdDSA JWT, rotating refresh cookies, & mandatory MFA on approvers.",
                },
                {
                  label: "ASYNC PIPELINE",
                  value: "45s Lease + Job Reaper",
                  desc: "SKIP LOCKED workers with anti-zombie conditional commits & MESHOPT/KTX2.",
                },
                {
                  label: "COMPLIANCE LEDGER",
                  value: "SHA-256 Chain + WORM",
                  desc: "Append-only partitioned audit logs with Merkle checkpoints archived to S3 WORM.",
                },
              ].map((spec) => (
                <div key={spec.label} className="border-b border-[#242429] p-5">
                  <div className="font-telemetry text-caption text-[#9898A0]">{spec.label}</div>
                  <div className="mt-1 font-telemetry text-body font-semibold text-[#EDEDEC]">
                    {spec.value}
                  </div>
                  <p className="mt-1.5 text-label text-[#9898A0]">{spec.desc}</p>
                </div>
              ))}
            </div>
          </div>
        </div>
      </section>

      {/* Footer */}
      <footer className="bg-[#161619]">
        <div className="mx-auto flex max-w-[1320px] flex-wrap items-center justify-between gap-4 px-6 py-8 sm:px-10">
          <div className="flex items-center gap-3">
            <span className="flex h-6 w-6 items-center justify-center rounded-[4px] bg-[#F2542D] text-[#111113]">
              <Box className="h-3.5 w-3.5" />
            </span>
            <span className="text-body font-semibold text-[#EDEDEC]">TESSERA v3.1</span>
            <span className="font-telemetry text-label text-[#9898A0]">
              Enterprise 3D Production &amp; Spatial Governance Studio
            </span>
          </div>
          <div className="flex flex-wrap items-center gap-3">
            <GhostButton
              onClick={() =>
                navigateTo(
                  currentUser ? "/dashboard/team" : "/login?next=%2Fdashboard%2Fteam"
                )
              }
            >
              Guest Share Links
            </GhostButton>
            <GhostButton onClick={() => navigateTo("/login")}>Sign In</GhostButton>
            <PrimaryButton onClick={() => navigateTo("/register")}>Create Account</PrimaryButton>
          </div>
        </div>
      </footer>
    </div>
  );
}
