import { Suspense, lazy, useEffect } from "react";
import { X } from "lucide-react";
import { DesignSystemSheet } from "./components/DesignSystemSheet";
import { AuthTenantPage } from "./features/auth/AuthTenantPage";
import { ForgotPasswordPage } from "./features/auth/ForgotPasswordPage";
import { LoginPage } from "./features/auth/LoginPage";
import { RegisterPage } from "./features/auth/RegisterPage";
import { ResetPasswordPage } from "./features/auth/ResetPasswordPage";
import { SecurityOfflinePage } from "./features/auth/SecurityOfflinePage";
import { CatalogDashboardPage } from "./features/dashboard/CatalogDashboardPage";
import { DashboardShell } from "./features/dashboard/DashboardShell";
import { OnboardingWizardPage } from "./features/dashboard/OnboardingWizardPage";
import { AuditLedgerPage } from "./features/governance/AuditLedgerPage";
import { ReleaseSignOffPage } from "./features/governance/ReleaseSignOffPage";
import { TeamRbacGuestPage } from "./features/governance/TeamRbacGuestPage";
import { WorkerArtifactsPage } from "./features/governance/WorkerArtifactsPage";
import { LandingPage } from "./features/landing/LandingPage";
import { StudioEditorShell } from "./features/studio/StudioEditorShell";
import { useAppRouter } from "./router/useAppRouter";
import { useAuthStore } from "./store/useAuthStore";
import { useGovernanceStore } from "./store/useGovernanceStore";
import { useViewportStore } from "./store/useViewportStore";

const AssetUploadPage = lazy(() =>
  import("./features/studio/AssetUploadPage").then((m) => ({ default: m.AssetUploadPage }))
);
const BranchLineagePage = lazy(() =>
  import("./features/studio/BranchLineagePage").then((m) => ({ default: m.BranchLineagePage }))
);
const BranchMergePage = lazy(() =>
  import("./features/studio/BranchMergePage").then((m) => ({ default: m.BranchMergePage }))
);
const GuestReviewPage = lazy(() =>
  import("./features/studio/GuestReviewPage").then((m) => ({ default: m.GuestReviewPage }))
);
const StudioWorkspacePage = lazy(() =>
  import("./features/studio/StudioWorkspacePage").then((m) => ({ default: m.StudioWorkspacePage }))
);

const studioLoaderFallback = (
  <div className="flex h-full w-full items-center justify-center bg-[#111113] font-telemetry text-label text-[#9898A0]">
    LOADING 3D STUDIO MODULE...
  </div>
);

export default function App() {
  const { pathname, route, navigate } = useAppRouter();
  const {
    currentUser,
    isDemoSandbox,
    exitDemoSandbox,
    toastMessage,
    clearToast,
  } = useAuthStore();
  const { activeSceneId, setActiveSceneId } = useGovernanceStore();
  const studioViewportMode = useViewportStore((s) => s.studioViewportMode);

  // Auto-dismiss transient feedback toast
  useEffect(() => {
    if (!toastMessage) return;
    const t = setTimeout(() => clearToast(), 3600);
    return () => clearTimeout(t);
  }, [toastMessage, clearToast]);

  // Route Guards:
  // 1. Protected routes require authentication -> redirect to /login?next=...
  // 2. Auth pages (/login, /register) redirect already signed-in users -> /dashboard
  useEffect(() => {
    const isProtected = route.kind === "dashboard" || route.kind === "studio";
    if (isProtected && !currentUser) {
      navigate(`/login?next=${encodeURIComponent(pathname)}`, true);
      return;
    }
    if ((route.kind === "login" || route.kind === "register") && currentUser) {
      navigate("/dashboard", true);
    }
  }, [route.kind, currentUser, pathname, navigate]);

  // Keep activeSceneId synchronized with /studio/:sceneId URL
  useEffect(() => {
    if (route.kind === "studio" && route.sceneId && route.sceneId !== activeSceneId) {
      setActiveSceneId(route.sceneId);
    }
  }, [route, activeSceneId, setActiveSceneId]);

  const renderSandboxBanner = () =>
    isDemoSandbox ? (
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-[#FBBF24]/40 bg-[#1E1E22] px-4 py-1.5 font-telemetry text-label text-[#FBBF24]">
        <span>
          UI Sandbox Mode — Non-Production (Offline UI simulation only; server authentication and persistence disabled)
        </span>
        <button
          type="button"
          onClick={exitDemoSandbox}
          className="rounded-[4px] border border-[#FBBF24]/50 bg-[#111113] px-2.5 py-0.5 text-label text-[#EDEDEC] transition-colors hover:border-[#F2542D] hover:text-[#F2542D]"
        >
          Exit Sandbox
        </button>
      </div>
    ) : null;

  const renderToast = () =>
    toastMessage ? (
      <div
        role="status"
        aria-live="polite"
        aria-atomic="true"
        className="fixed right-4 bottom-4 z-50 flex max-w-md items-center gap-3 rounded-[6px] border border-[#323238] bg-[#161619] px-3.5 py-2.5 font-telemetry text-label text-[#EDEDEC] shadow-2xl"
      >
        <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-[#34D399]" />
        <span>{toastMessage}</span>
        <button
          type="button"
          onClick={clearToast}
          aria-label="Dismiss Notification"
          className="rounded text-[#9898A0] hover:text-[#EDEDEC] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D]"
        >
          <X aria-hidden="true" className="h-3.5 w-3.5" />
        </button>
      </div>
    ) : null;

  // Public Routes
  if (route.kind === "landing") {
    return (
      <>
        {renderSandboxBanner()}
        <LandingPage />
        {renderToast()}
      </>
    );
  }

  if (route.kind === "login") {
    return (
      <>
        <LoginPage />
        {renderToast()}
      </>
    );
  }

  if (route.kind === "register") {
    return (
      <>
        <RegisterPage />
        {renderToast()}
      </>
    );
  }

  if (route.kind === "forgot-password") {
    return (
      <>
        <ForgotPasswordPage />
        {renderToast()}
      </>
    );
  }

  if (route.kind === "reset-password") {
    return (
      <>
        <ResetPasswordPage token={route.token} />
        {renderToast()}
      </>
    );
  }

  if (route.kind === "guest-preview") {
    return (
      <div className="flex h-screen w-screen flex-col overflow-hidden bg-[#111113] text-[#EDEDEC]">
        {renderSandboxBanner()}
        <div className="min-h-0 flex-1 overflow-hidden">
          <Suspense fallback={studioLoaderFallback}>
            <GuestReviewPage token={route.token} />
          </Suspense>
        </div>
        {renderToast()}
      </div>
    );
  }

  // While redirecting unauthenticated user away from protected routes
  if (!currentUser) {
    return <LoginPage />;
  }

  // Protected Figma-Style Account Dashboard (`/dashboard/*`)
  if (route.kind === "dashboard") {
    const renderDashboardBody = () => {
      switch (route.section) {
        case "recents":
          return <CatalogDashboardPage mode="recents" />;
        case "scenes":
          return <CatalogDashboardPage mode="scenes" />;
        case "new-scene":
          return <OnboardingWizardPage />;
        case "upload":
          return (
            <Suspense fallback={studioLoaderFallback}>
              <AssetUploadPage />
            </Suspense>
          );
        case "team":
          return <TeamRbacGuestPage />;
        case "releases":
          return <ReleaseSignOffPage />;
        case "workers":
          return <WorkerArtifactsPage />;
        case "audit":
          return <AuditLedgerPage />;
        case "account":
          return <SecurityOfflinePage />;
        case "tenants":
          return <AuthTenantPage />;
        case "design-system":
          return <DesignSystemSheet />;
      }
    };

    return (
      <div className="flex h-screen w-screen flex-col overflow-hidden bg-[#111113] text-[#EDEDEC]">
        {renderSandboxBanner()}
        <div className="min-h-0 flex-1 overflow-hidden">
          <DashboardShell section={route.section}>{renderDashboardBody()}</DashboardShell>
        </div>
        {renderToast()}
      </div>
    );
  }

  // Protected Figma-Style 3D Studio Editor (`/studio/:sceneId/*`)
  const renderStudioBody = () => {
    switch (route.section) {
      case "viewport":
        return (
          <Suspense fallback={studioLoaderFallback}>
            <StudioWorkspacePage forcedMode={studioViewportMode} />
          </Suspense>
        );
      case "upload":
        return (
          <Suspense fallback={studioLoaderFallback}>
            <AssetUploadPage />
          </Suspense>
        );
      case "branches":
        return (
          <Suspense fallback={studioLoaderFallback}>
            <BranchLineagePage />
          </Suspense>
        );
      case "merge":
        return (
          <Suspense fallback={studioLoaderFallback}>
            <BranchMergePage />
          </Suspense>
        );
      case "release":
        return <ReleaseSignOffPage />;
      case "share":
        return <TeamRbacGuestPage />;
    }
  };

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-[#111113] text-[#EDEDEC]">
      {renderSandboxBanner()}
      <div className="min-h-0 flex-1 overflow-hidden">
        <StudioEditorShell sceneId={route.sceneId} section={route.section}>
          {renderStudioBody()}
        </StudioEditorShell>
      </div>
      {renderToast()}
    </div>
  );
}
