import { useEffect, useRef, useState } from "react";
import {
  ArrowLeft,
  Ban,
  Camera,
  Eye,
  Lock,
  MessageSquarePlus,
  RefreshCw,
} from "lucide-react";
import { API_BASE_URL, ApiClientError, apiClient } from "../../api/client";
import { GhostButton, PrimaryButton, StatusDot } from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";
import { useAuthStore } from "../../store/useAuthStore";
import type { GuestReviewBootstrapDto, SpatialAnnotationDto } from "../../types/protocol";
import { ViewportCanvas } from "./ViewportCanvas";

const CAMERA_PRESETS = ["Hero 3/4 Front", "Rear Aero Diffuser", "Top Orthographic"] as const;

type GuestReviewStatus = "loading" | "ready" | "gone" | "error";

/** Resolves the token exclusively from `/guest/:token`, `?token=`, or the optional route prop. */
function readGuestToken(explicitToken?: string): string | null {
  if (explicitToken && explicitToken.trim()) return explicitToken.trim();
  if (typeof window === "undefined") return null;

  const path = window.location.pathname.replace(/\/+$/, "");
  const pathMatch = path.match(/^\/guest\/([^/]+)$/);
  if (pathMatch?.[1]) {
    try {
      return decodeURIComponent(pathMatch[1]);
    } catch {
      return null;
    }
  }

  const url = new URL(window.location.href);
  const queryToken = url.searchParams.get("token");
  if (queryToken?.trim()) return queryToken.trim();

  const hashToken = new URLSearchParams(url.hash.replace(/^#/, "")).get("token");
  if (hashToken?.trim()) return hashToken.trim();

  return null;
}

/** The backend returns `/api/v1/...` asset paths; resolve them against the configured API origin. */
function resolveGuestAssetUrl(rawUrl: string | null | undefined): string | null {
  if (!rawUrl) return null;
  if (/^https?:\/\//i.test(rawUrl)) return rawUrl;
  try {
    const apiBase = new URL(API_BASE_URL);
    if (rawUrl.startsWith("/api/v1/")) {
      return `${apiBase.origin}${rawUrl}`;
    }
    return new URL(rawUrl, `${API_BASE_URL}/`).toString();
  } catch {
    return rawUrl;
  }
}

/**
 * Canvas-composited, repeating diagonal watermark (`AUDIT-P2-24`).
 * Drawn into a 2D canvas rather than editable DOM text and periodically redrawn
 * so clearing the canvas or resizing the viewport restores the watermark.
 */
function CanvasWatermarkOverlay({ text, detail }: { text: string; detail: string }) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const host = canvas.parentElement;
    if (!host) return;

    let disposed = false;

    const draw = () => {
      if (disposed) return;
      const width = Math.max(1, Math.floor(host.clientWidth || 1));
      const height = Math.max(1, Math.floor(host.clientHeight || 1));
      const dpr = Math.min(Math.max(window.devicePixelRatio || 1, 1), 2);
      const pixelWidth = Math.floor(width * dpr);
      const pixelHeight = Math.floor(height * dpr);
      if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
        canvas.width = pixelWidth;
        canvas.height = pixelHeight;
      }

      let ctx: CanvasRenderingContext2D | null = null;
      try {
        ctx = canvas.getContext("2d");
      } catch {
        ctx = null;
      }
      if (!ctx) return;

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, width, height);
      ctx.save();
      ctx.globalAlpha = 0.11;
      ctx.fillStyle = "#EDEDEC";
      ctx.font = '600 12px ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace';
      ctx.textBaseline = "middle";

      const label = `${text} • ${detail}`.replace(/\s+/g, " ").trim().toUpperCase();
      const stepX = 390;
      const stepY = 112;
      const diagonal = Math.hypot(width, height);

      ctx.translate(width / 2, height / 2);
      ctx.rotate(-Math.PI / 6);
      ctx.translate(-diagonal / 2, -diagonal / 2);
      for (let y = -stepY; y <= diagonal + stepY; y += stepY) {
        const rowOffset = Math.abs(Math.round(y / stepY)) % 2 === 0 ? 0 : stepX / 2;
        for (let x = -stepX; x <= diagonal + stepX; x += stepX) {
          ctx.fillText(label, x + rowOffset, y);
        }
      }
      ctx.restore();
    };

    draw();

    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(() => draw());
      observer.observe(host);
    }
    window.addEventListener("resize", draw);
    // Defensive periodic redraw restores the canvas watermark after tampering.
    const redrawTimer = window.setInterval(draw, 1500);

    return () => {
      disposed = true;
      observer?.disconnect();
      window.removeEventListener("resize", draw);
      window.clearInterval(redrawTimer);
    };
  }, [text, detail]);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      data-tessera-watermark="true"
      className="pointer-events-none absolute inset-0 z-10 h-full w-full select-none"
    />
  );
}

/** Screen 12 — Token-Scoped External Guest Review (`/guest/:token`) with Canvas Watermark & Server `410 Gone`. */
export function GuestReviewPage({ token: explicitToken }: { token?: string } = {}) {
  const currentUser = useAuthStore((s) => s.currentUser);

  const [status, setStatus] = useState<GuestReviewStatus>("loading");
  const [dto, setDto] = useState<GuestReviewBootstrapDto | null>(null);
  const [errorCode, setErrorCode] = useState<string | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);

  const [preset, setPreset] = useState<(typeof CAMERA_PRESETS)[number]>("Hero 3/4 Front");
  const [guestNote, setGuestNote] = useState("");
  const [guestPins, setGuestPins] = useState<SpatialAnnotationDto[]>([]);
  const [activePinId, setActivePinId] = useState<string | null>(null);

  const backTarget = currentUser ? "/dashboard" : "/";
  const backLabel = currentUser ? "Back to Dashboard" : "Back to TESSERA";

  useEffect(() => {
    let active = true;
    const token = readGuestToken(explicitToken);

    setDto(null);
    setErrorCode(null);
    setErrorMessage(null);
    setGuestPins([]);
    setActivePinId(null);
    setGuestNote("");

    if (!token) {
      setStatus("gone");
      setErrorCode("ERR_GUEST_LINK_INVALID_OR_EXHAUSTED");
      setErrorMessage("A valid guest review token is required.");
      return;
    }

    setStatus("loading");
    void apiClient
      .redeemGuestLink(token)
      .then((bootstrap) => {
        if (!active) return;
        setDto(bootstrap);
        setStatus("ready");
      })
      .catch((err: unknown) => {
        if (!active) return;
        if (err instanceof ApiClientError) {
          setErrorCode(err.code);
          setErrorMessage(err.message);
          if (err.status === 410 || err.code === "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED") {
            setStatus("gone");
            return;
          }
          setStatus("error");
          return;
        }
        setErrorCode("ERR_GUEST_REVIEW_LOAD_FAILED");
        setErrorMessage(
          err instanceof Error ? err.message : "Unable to load this guest review link."
        );
        setStatus("error");
      });

    return () => {
      active = false;
    };
  }, [explicitToken, reloadNonce]);

  const assetUrl = resolveGuestAssetUrl(dto?.asset_download_url);
  const canComment = status === "ready" && Boolean(dto?.allow_commenting);
  const watermarkText = dto?.watermark_text?.trim() || "CONFIDENTIAL";
  const watermarkDetail = dto
    ? `${dto.scene_name} • ${dto.branch_name} • ${new Date().toISOString().slice(0, 10)}`
    : "";

  const handleAddGuestPin = () => {
    if (!canComment || status !== "ready") return;
    const note = guestNote.trim();
    if (!note) return;
    const nextNumber = guestPins.length + 1;
    const pin: SpatialAnnotationDto = {
      id: `guest-pin-${Date.now()}-${nextNumber}`,
      branch_id: "",
      asset_version_id: "",
      pin_number: nextNumber,
      position: { x: 0.4, y: 0.45, z: 0.6 },
      normal: { x: 0, y: 1, z: 0 },
      camera_position: { x: 2.8, y: 1.85, z: 3.0 },
      camera_target: { x: 0.4, y: 0.45, z: 0.6 },
      title: `Client: ${note}`,
      body: "Guest review annotation request.",
      severity: "INFO",
      status: "OPEN",
      author_user_id: null,
      author_guest_link_id: null,
      guest_display_name: "Guest Reviewer",
      created_at: new Date().toISOString(),
    };
    setGuestPins((prev) => [...prev, pin]);
    setActivePinId(pin.id);
    setGuestNote("");
  };

  if (status === "loading") {
    return (
      <div className="flex h-full flex-col items-center justify-center bg-[#111113] p-6 text-center">
        <div className="font-telemetry text-label text-[#9898A0] uppercase">
          Verifying Guest Review Token...
        </div>
      </div>
    );
  }

  if (status === "gone") {
    return (
      <div className="flex h-full flex-col items-center justify-center bg-[#111113] p-6 text-center">
        <div
          role="alert"
          className="w-full max-w-md border border-[#242429] bg-[#161619] p-6"
        >
          <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-[4px] border border-[#F87171]/40 bg-[#111113]">
            <Ban className="h-5 w-5 text-[#F87171]" />
          </div>
          <div className="mt-3 font-telemetry text-label text-[#F87171] uppercase">
            HTTP 410 Gone &bull; {errorCode ?? "ERR_GUEST_LINK_INVALID_OR_EXHAUSTED"}
          </div>
          <h1 className="mt-1 text-[18px] font-semibold text-[#EDEDEC]">
            Review Link Expired or Revoked
          </h1>
          <p className="mt-2 text-label text-[#9898A0]">
            {errorMessage ??
              "This external guest preview link has been revoked by the studio administrator or has reached its atomic max_views quota. Request a fresh 256-bit share link from your producer."}
          </p>
          <div className="mt-5 flex flex-wrap justify-center gap-2">
            <PrimaryButton onClick={() => navigateTo(backTarget)}>
              <ArrowLeft className="h-3.5 w-3.5" />
              {backLabel}
            </PrimaryButton>
          </div>
        </div>
      </div>
    );
  }

  if (status === "error" || !dto) {
    return (
      <div className="flex h-full flex-col items-center justify-center bg-[#111113] p-6 text-center">
        <div
          role="alert"
          className="w-full max-w-md border border-[#242429] bg-[#161619] p-6"
        >
          <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-[4px] border border-[#FBBF24]/40 bg-[#111113]">
            <Ban className="h-5 w-5 text-[#FBBF24]" />
          </div>
          <div className="mt-3 font-telemetry text-label text-[#FBBF24] uppercase">
            {errorCode ?? "ERR_GUEST_REVIEW_LOAD_FAILED"}
          </div>
          <h1 className="mt-1 text-[18px] font-semibold text-[#EDEDEC]">
            Unable to Load Guest Review
          </h1>
          <p className="mt-2 text-label text-[#9898A0]">
            {errorMessage ?? "The guest review service could not be reached."}
          </p>
          <div className="mt-5 flex flex-wrap justify-center gap-2">
            <GhostButton onClick={() => setReloadNonce((n) => n + 1)}>
              <RefreshCw className="h-3.5 w-3.5" />
              Retry
            </GhostButton>
            <PrimaryButton onClick={() => navigateTo(backTarget)}>
              <ArrowLeft className="h-3.5 w-3.5" />
              {backLabel}
            </PrimaryButton>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="relative flex h-full flex-col overflow-hidden bg-[#111113]">
      {/* Minimal Distraction-Free Client Header */}
      <div className="z-20 flex flex-wrap items-center justify-between gap-2 border-b border-[#242429] bg-[#161619] px-5 py-2.5">
        <div className="flex items-center gap-3">
          <GhostButton onClick={() => navigateTo(backTarget)}>
            <ArrowLeft className="h-3.5 w-3.5" />
            {backLabel}
          </GhostButton>
          <span className="text-body font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            TESSERA GUEST PREVIEW
          </span>
          <span className="hidden font-telemetry text-label text-[#9898A0] sm:inline">
            {dto.scene_name} &bull; {dto.branch_name}
          </span>
        </div>
        <div className="flex items-center gap-2">
          <span className="inline-flex items-center gap-1.5 font-telemetry text-label text-[#9898A0]">
            <Eye className="h-3.5 w-3.5" />
            {dto.remaining_views} views remaining
          </span>
          <StatusDot
            tone={canComment ? "cyan" : "muted"}
            label={canComment ? "COMMENT ENABLED" : "READ-ONLY"}
          />
        </div>
      </div>

      {/* Full 3D Canvas + Canvas-Composited Repeating Diagonal Watermark */}
      <div className="relative min-h-0 flex-1">
        <ViewportCanvas
          nodes={[]}
          selectedNodeId=""
          shadingMode="Lit PBR"
          activeGizmoAxis={null}
          glbUrl={assetUrl}
          annotations={guestPins}
          activePinId={activePinId}
          onSelectPin={(id) => setActivePinId(id)}
          hotSwapped
        />

        <CanvasWatermarkOverlay text={watermarkText} detail={watermarkDetail} />

        {/* Camera Presets & Guest Comment Bar */}
        <div className="absolute bottom-4 left-1/2 z-20 flex max-w-[95%] -translate-x-1/2 flex-wrap items-center gap-2 rounded-[6px] border border-[#323238] bg-[#1E1E22]/90 px-3 py-2 backdrop-blur-md">
          <Camera className="h-3.5 w-3.5 text-[#9898A0]" aria-hidden="true" />
          {CAMERA_PRESETS.map((p) => (
            <GhostButton key={p} active={preset === p} onClick={() => setPreset(p)}>
              {p}
            </GhostButton>
          ))}
          <span className="h-4 w-[1px] bg-[#242429]" />
          {canComment ? (
            <>
              <label htmlFor="guest-review-comment" className="sr-only">
                Add client pin comment
              </label>
              <input
                id="guest-review-comment"
                value={guestNote}
                onChange={(e) => setGuestNote(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    handleAddGuestPin();
                  }
                }}
                placeholder="Add client pin comment..."
                maxLength={280}
                className="w-44 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-1 text-label text-[#EDEDEC]"
              />
              <PrimaryButton onClick={handleAddGuestPin} disabled={!guestNote.trim()}>
                <MessageSquarePlus className="h-3.5 w-3.5" />
                Pin Note
              </PrimaryButton>
            </>
          ) : (
            <span className="inline-flex items-center gap-1.5 font-telemetry text-caption text-[#9898A0]">
              <Lock className="h-3.5 w-3.5" />
              Commenting disabled by studio owner
            </span>
          )}
        </div>
      </div>
    </div>
  );
}
