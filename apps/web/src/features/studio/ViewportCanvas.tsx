import type {
  GizmoAxis,
  RemoteCursor,
  SceneGraphNode,
  ShadingMode,
} from "../../store/useStudioStore";
import type { SpatialAnnotationDto } from "../../types/protocol";
import { StudioViewport } from "./viewport/StudioViewport";

export interface ViewportCanvasProps {
  nodes: SceneGraphNode[];
  selectedNodeId: string;
  shadingMode: ShadingMode;
  activeGizmoAxis: GizmoAxis;
  glbUrl?: string | null;
  remoteCursors?: RemoteCursor[];
  annotations?: SpatialAnnotationDto[];
  activePinId?: string | null;
  onSelectPin?: (id: string) => void;
  onTransformNode?: (nodeId: string, position: [number, number, number]) => void;
  onPointerMove3D?: (position: [number, number, number]) => void;
  hotSwapped?: boolean;
  tintAccent?: string;
}

/**
 * Backwards-compatible wrapper around `StudioViewport` used by Landing,
 * Branch Merge, and Guest Review surfaces.
 */
export function ViewportCanvas(props: ViewportCanvasProps) {
  return (
    <StudioViewport
      nodes={props.nodes}
      selectedNodeId={props.selectedNodeId}
      shadingMode={props.shadingMode}
      activeGizmoAxis={props.activeGizmoAxis}
      activeTool={props.onTransformNode ? "translate" : "select"}
      glbUrl={props.glbUrl}
      remoteCursors={props.remoteCursors}
      annotations={props.annotations}
      activePinId={props.activePinId}
      onSelectPin={props.onSelectPin}
      onTransformNode={props.onTransformNode}
      onPointerMove3D={props.onPointerMove3D}
      hotSwapped={props.hotSwapped}
      tintAccent={props.tintAccent}
    />
  );
}
