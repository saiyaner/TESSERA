import { Focus } from "lucide-react";

export type CameraPresetView = "front" | "back" | "right" | "left" | "top" | "iso";

const VIEW_BUTTONS: Array<{ id: CameraPresetView; label: string; title: string }> = [
  { id: "top", label: "TOP", title: "Top View" },
  { id: "front", label: "F", title: "Front View" },
  { id: "right", label: "R", title: "Right View" },
  { id: "back", label: "B", title: "Back View" },
  { id: "left", label: "L", title: "Left View" },
  { id: "iso", label: "ISO", title: "Isometric View" },
];

/**
 * Lightweight HTML/SVG interactive ViewCube (zero extra WebGL context).
 */
export function ViewCubeGizmo({
  onSelectView,
  onFocusSelected,
}: {
  onSelectView: (view: CameraPresetView) => void;
  onFocusSelected: () => void;
}) {
  return (
    <div
      className="pointer-events-auto flex flex-col items-end gap-1.5 select-none"
      aria-label="Camera ViewCube"
    >
      <div className="rounded-[6px] border border-[#242429] bg-[#161619]/88 p-1.5 backdrop-blur-md">
        <div className="mb-1 flex items-center justify-between gap-2 px-0.5">
          <svg
            width="20"
            height="20"
            viewBox="0 0 24 24"
            fill="none"
            className="shrink-0"
            aria-hidden="true"
          >
            <polygon points="12,2 21,7 12,12 3,7" fill="#2A2A32" stroke="#5C5C64" strokeWidth="1" />
            <polygon points="3,7 12,12 12,22 3,17" fill="#1E1E24" stroke="#5C5C64" strokeWidth="1" />
            <polygon points="21,7 12,12 12,22 21,17" fill="#161619" stroke="#F2542D" strokeWidth="1" />
          </svg>
          <span className="font-telemetry text-caption tracking-[0.06em] text-[#9898A0] uppercase">
            View
          </span>
        </div>

        <div className="grid grid-cols-3 gap-1">
          {VIEW_BUTTONS.map((btn) => (
            <button
              key={btn.id}
              type="button"
              title={btn.title}
              onClick={() => onSelectView(btn.id)}
              className="flex h-[22px] w-[28px] items-center justify-center rounded-[3px] border border-[#242429] bg-[#111113] font-telemetry text-caption font-medium text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC]"
            >
              {btn.label}
            </button>
          ))}
        </div>

        <button
          type="button"
          title="Focus Selected Node (F)"
          onClick={onFocusSelected}
          className="mt-1 flex h-[22px] w-full items-center justify-center gap-1 rounded-[3px] border border-[#242429] bg-[#111113] font-telemetry text-caption text-[#9898A0] transition-colors hover:border-[#F2542D] hover:text-[#EDEDEC]"
        >
          <Focus className="h-2.5 w-2.5 text-[#F2542D]" />
          Focus (F)
        </button>
      </div>
    </div>
  );
}
