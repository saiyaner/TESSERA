import { useState } from "react";
import { ArrowLeft, Ban, Camera, Eye, MessageSquarePlus } from "lucide-react";
import { GhostButton, PrimaryButton, StatusDot } from "../../components/ui";
import { navigateTo } from "../../router/useAppRouter";
import { useStudioStore } from "../../store/useStudioStore";
import { ViewportCanvas } from "./ViewportCanvas";

const CAMERA_PRESETS = ["Hero 3/4 Front", "Rear Aero Diffuser", "Top Orthographic"] as const;

/** Screen 12 — External Guest Review Presentation with Repeating Diagonal Watermark (`opacity 0.08`) & `HTTP 410 Gone`. */
export function GuestReviewPage() {
  const {
    currentUser,
    nodes,
    annotations,
    activePinId,
    setActivePinId,
    dropPin,
    guestPresentationRevoked,
    setGuestPresentationRevoked,
  } = useStudioStore();

  const [preset, setPreset] = useState<(typeof CAMERA_PRESETS)[number]>("Hero 3/4 Front");
  const [guestNote, setGuestNote] = useState("");
  const backTarget = currentUser ? "/dashboard" : "/";
  const backLabel = currentUser ? "Back to Dashboard" : "Back to TESSERA";

  // Clean HTTP 410 Gone view when share link is revoked or expired
  if (guestPresentationRevoked) {
    return (
      <div className="flex h-full flex-col items-center justify-center bg-[#111113] p-6 text-center">
        <div className="w-full max-w-md border border-[#242429] bg-[#161619] p-6">
          <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-[4px] border border-[#F87171]/40 bg-[#111113]">
            <Ban className="h-5 w-5 text-[#F87171]" />
          </div>
          <div className="mt-3 font-telemetry text-[11px] text-[#F87171] uppercase">
            HTTP 410 Gone &bull; ERR_GUEST_LINK_INVALID_OR_EXHAUSTED
          </div>
          <h1 className="mt-1 text-[18px] font-semibold text-[#EDEDEC]">
            Review Link Expired or Revoked
          </h1>
          <p className="mt-2 text-[12px] text-[#9898A0]">
            This external guest preview link has been revoked by the studio administrator or has reached its atomic `max_views` quota. Request a fresh 256-bit share link from your producer.
          </p>
          <div className="mt-5 flex flex-wrap justify-center gap-2">
            <GhostButton onClick={() => setGuestPresentationRevoked(false)}>
              Restore Active Preview (Demo)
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
          <span className="text-[13px] font-semibold tracking-[-0.02em] text-[#EDEDEC]">
            TESSERA GUEST PREVIEW
          </span>
          <span className="hidden font-telemetry text-[11px] text-[#9898A0] sm:inline">
            EV-09 Carbon Monocoque &bull; main
          </span>
        </div>
        <div className="flex items-center gap-2">
          <span className="inline-flex items-center gap-1.5 font-telemetry text-[11px] text-[#9898A0]">
            <Eye className="h-3.5 w-3.5" />
            11 views remaining
          </span>
          <StatusDot tone="sage" label="READ-ONLY" />
          <GhostButton onClick={() => setGuestPresentationRevoked(true)}>
            Preview HTTP 410 Gone
          </GhostButton>
        </div>
      </div>

      {/* Full 3D Canvas + Repeating Diagonal Watermark (`opacity: 0.08`) */}
      <div className="relative min-h-0 flex-1">
        <ViewportCanvas
          nodes={nodes}
          selectedNodeId=""
          shadingMode="Lit PBR"
          activeGizmoAxis={null}
          annotations={annotations}
          activePinId={activePinId}
          onSelectPin={setActivePinId}
          hotSwapped
        />

        {/* Repeating Diagonal Watermark Layer (`opacity: 0.08`) */}
        <div
          aria-hidden="true"
          className="pointer-events-none absolute inset-0 z-10 overflow-hidden select-none"
          style={{ opacity: 0.08 }}
        >
          <div className="grid -rotate-24 scale-150 grid-cols-3 gap-12 p-8 font-telemetry text-[13px] font-semibold tracking-[0.18em] text-[#EDEDEC] uppercase">
            {Array.from({ length: 18 }).map((_, i) => (
              <div key={i} className="whitespace-nowrap">
                CONFIDENTIAL &bull; KINETIX OEM PREVIEW &bull; 2026-12-12
              </div>
            ))}
          </div>
        </div>

        {/* Camera Presets & Guest Comment Bar */}
        <div className="absolute bottom-4 left-1/2 z-20 flex max-w-[95%] -translate-x-1/2 flex-wrap items-center gap-2 rounded-[6px] border border-[#323238] bg-[#1E1E22]/90 px-3 py-2 backdrop-blur-md">
          <Camera className="h-3.5 w-3.5 text-[#9898A0]" />
          {CAMERA_PRESETS.map((p) => (
            <GhostButton key={p} active={preset === p} onClick={() => setPreset(p)}>
              {p}
            </GhostButton>
          ))}
          <span className="h-4 w-[1px] bg-[#242429]" />
          <input
            value={guestNote}
            onChange={(e) => setGuestNote(e.target.value)}
            placeholder="Add client pin comment..."
            className="w-44 rounded-[4px] border border-[#242429] bg-[#111113] px-2 py-1 text-[12px] text-[#EDEDEC]"
          />
          <PrimaryButton
            onClick={() => {
              if (!guestNote.trim()) return;
              dropPin(`Client: ${guestNote.trim()}`, "INFO");
              setGuestNote("");
            }}
          >
            <MessageSquarePlus className="h-3.5 w-3.5" />
            Pin Note
          </PrimaryButton>
        </div>
      </div>
    </div>
  );
}
