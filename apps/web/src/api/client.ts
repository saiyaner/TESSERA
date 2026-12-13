import type {
  ApiErrorResponse,
  ApproveReleaseRequest,
  AssetVersionDto,
  AuditChainVerificationDto,
  BoundedBudgetOverrideRequest,
  BranchDto,
  CompleteUploadRequest,
  CreateAnnotationRequest,
  CreateBranchRequest,
  CreateOrganizationRequest,
  CreateSceneRequest,
  CreateWorkspaceRequest,
  InitiateUploadRequest,
  InitiateUploadResponse,
  IssueWsTicketRequest,
  IssueWsTicketResponse,
  LoginRequest,
  LoginResponse,
  MfaEnrollResponse,
  MfaVerifyRequest,
  OrganizationDto,
  RefreshTokenResponse,
  RegisterRequest,
  ReleaseApprovalDto,
  ReleaseGateEvaluationDto,
  SceneDto,
  SpatialAnnotationDto,
  WorkspaceDto,
} from "../types/protocol";

const DEFAULT_API_BASE = "http://localhost:8080/api/v1";
const DEFAULT_WS_BASE = "ws://localhost:8080/ws/v1";

export const API_BASE_URL: string =
  (import.meta.env.VITE_API_BASE_URL as string | undefined)?.replace(/\/+$/, "") ||
  DEFAULT_API_BASE;

export const WS_BASE_URL: string =
  (import.meta.env.VITE_WS_BASE_URL as string | undefined)?.replace(/\/+$/, "") ||
  DEFAULT_WS_BASE;

export class ApiClientError extends Error {
  readonly status: number;
  readonly code: string;
  readonly isNetworkError: boolean;

  constructor(status: number, code: string, message: string, isNetworkError = false) {
    super(message);
    this.name = "ApiClientError";
    this.status = status;
    this.code = code;
    this.isNetworkError = isNetworkError;
  }
}

class TesseraApiClient {
  private accessToken: string | null = null;
  private refreshPromise: Promise<string | null> | null = null;

  getAccessToken(): string | null {
    return this.accessToken;
  }

  setAccessToken(token: string | null): void {
    this.accessToken = token;
  }

  private async request<T>(
    path: string,
    options: RequestInit = {},
    allowRefreshRetry = true
  ): Promise<T> {
    const headers = new Headers(options.headers);
    if (!headers.has("Accept")) headers.set("Accept", "application/json");
    if (options.body && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    if (this.accessToken) {
      headers.set("Authorization", `Bearer ${this.accessToken}`);
    }

    let response: Response;
    try {
      response = await fetch(`${API_BASE_URL}${path}`, {
        ...options,
        headers,
        credentials: "include",
      });
    } catch (err) {
      throw new ApiClientError(
        0,
        "ERR_BACKEND_UNREACHABLE",
        err instanceof Error ? err.message : "Failed to reach TESSERA backend",
        true
      );
    }

    // Automatic rotating refresh-cookie retry on 401
    if (
      response.status === 401 &&
      allowRefreshRetry &&
      !path.startsWith("/auth/login") &&
      !path.startsWith("/auth/register") &&
      !path.startsWith("/auth/refresh")
    ) {
      const refreshed = await this.refreshAccessToken();
      if (refreshed) {
        return this.request<T>(path, options, false);
      }
    }

    if (!response.ok) {
      let code = `HTTP_${response.status}`;
      let message = response.statusText || "Request failed";
      try {
        const body = (await response.json()) as Partial<ApiErrorResponse>;
        if (body.code) code = body.code;
        if (body.message) message = body.message;
      } catch {
        // Non-JSON error body
      }
      throw new ApiClientError(response.status, code, message, false);
    }

    if (response.status === 204) {
      return undefined as T;
    }
    return (await response.json()) as T;
  }

  async refreshAccessToken(): Promise<string | null> {
    if (this.refreshPromise) return this.refreshPromise;
    this.refreshPromise = (async () => {
      try {
        const res = await this.request<RefreshTokenResponse>(
          "/auth/refresh",
          { method: "POST" },
          false
        );
        this.accessToken = res.access_token;
        return res.access_token;
      } catch {
        this.accessToken = null;
        return null;
      } finally {
        this.refreshPromise = null;
      }
    })();
    return this.refreshPromise;
  }

  // ---------------------------------------------------------------------------
  // Domain 1: Auth, Registration, & One-Time WS Tickets
  // ---------------------------------------------------------------------------

  async register(req: RegisterRequest): Promise<LoginResponse> {
    const res = await this.request<LoginResponse>("/auth/register", {
      method: "POST",
      body: JSON.stringify(req),
    });
    this.accessToken = res.access_token;
    return res;
  }

  async login(req: LoginRequest): Promise<LoginResponse> {
    const res = await this.request<LoginResponse>("/auth/login", {
      method: "POST",
      body: JSON.stringify(req),
    });
    this.accessToken = res.access_token;
    return res;
  }

  async issueWsTicket(req: IssueWsTicketRequest): Promise<IssueWsTicketResponse> {
    return this.request<IssueWsTicketResponse>("/ws-tickets", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async enrollMfa(): Promise<MfaEnrollResponse> {
    return this.request<MfaEnrollResponse>("/auth/mfa/enroll", {
      method: "POST",
    });
  }

  async verifyMfa(req: MfaVerifyRequest): Promise<{ mfa_enabled: boolean }> {
    return this.request<{ mfa_enabled: boolean }>("/auth/mfa/verify", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  // ---------------------------------------------------------------------------
  // Domain 14: 6-Gate Release Sign-Off & Bounded Override
  // ---------------------------------------------------------------------------

  async getReleaseGate(branchId: string): Promise<ReleaseGateEvaluationDto> {
    return this.request<ReleaseGateEvaluationDto>(
      `/branches/${encodeURIComponent(branchId)}/release-gate`,
      { method: "GET" }
    );
  }

  async approveRelease(
    branchId: string,
    req: ApproveReleaseRequest
  ): Promise<ReleaseApprovalDto> {
    return this.request<ReleaseApprovalDto>(
      `/branches/${encodeURIComponent(branchId)}/release-approvals`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
  }

  async applyBudgetOverride(
    assetVersionId: string,
    req: BoundedBudgetOverrideRequest
  ): Promise<AssetVersionDto> {
    return this.request<AssetVersionDto>(
      `/asset-versions/${encodeURIComponent(assetVersionId)}/budget-override`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
  }

  // ---------------------------------------------------------------------------
  // Domains 2–6 & 11: Organizations, Workspaces, Scenes, Branches, Annotations
  // ---------------------------------------------------------------------------

  async listOrganizations(): Promise<OrganizationDto[]> {
    return this.request<OrganizationDto[]>("/organizations", { method: "GET" });
  }

  async createOrganization(req: CreateOrganizationRequest): Promise<OrganizationDto> {
    return this.request<OrganizationDto>("/organizations", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async listWorkspaces(): Promise<WorkspaceDto[]> {
    return this.request<WorkspaceDto[]>("/workspaces", { method: "GET" });
  }

  async createWorkspace(req: CreateWorkspaceRequest): Promise<WorkspaceDto> {
    return this.request<WorkspaceDto>("/workspaces", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async listScenes(workspaceId?: string): Promise<SceneDto[]> {
    const qs = workspaceId ? `?workspace_id=${encodeURIComponent(workspaceId)}` : "";
    return this.request<SceneDto[]>(`/scenes${qs}`, { method: "GET" });
  }

  async createScene(req: CreateSceneRequest): Promise<SceneDto> {
    return this.request<SceneDto>("/scenes", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async listBranches(sceneId?: string): Promise<BranchDto[]> {
    const path = sceneId
      ? `/scenes/${encodeURIComponent(sceneId)}/branches`
      : "/branches";
    return this.request<BranchDto[]>(path, { method: "GET" });
  }

  async createBranch(sceneId: string, req: CreateBranchRequest): Promise<BranchDto> {
    return this.request<BranchDto>(`/scenes/${encodeURIComponent(sceneId)}/branches`, {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async listAnnotations(branchId: string): Promise<SpatialAnnotationDto[]> {
    return this.request<SpatialAnnotationDto[]>(
      `/branches/${encodeURIComponent(branchId)}/annotations`,
      { method: "GET" }
    );
  }

  async createAnnotation(
    branchId: string,
    req: CreateAnnotationRequest
  ): Promise<SpatialAnnotationDto> {
    return this.request<SpatialAnnotationDto>(
      `/branches/${encodeURIComponent(branchId)}/annotations`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
  }

  // ---------------------------------------------------------------------------
  // Domain 7: Presigned Multipart S3 Uploads (`AC-09`)
  // ---------------------------------------------------------------------------

  async initiateUpload(
    branchId: string,
    req: InitiateUploadRequest
  ): Promise<InitiateUploadResponse> {
    return this.request<InitiateUploadResponse>(
      `/branches/${encodeURIComponent(branchId)}/uploads/initiate`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
  }

  async uploadPresignedPart(presignedUrl: string, chunk: Uint8Array): Promise<string> {
    const body = new Blob([
      chunk.buffer.slice(chunk.byteOffset, chunk.byteOffset + chunk.byteLength) as ArrayBuffer,
    ]);
    const res = await fetch(presignedUrl, {
      method: "PUT",
      body,
    });
    if (!res.ok) {
      throw new ApiClientError(
        res.status,
        "ERR_S3_PART_UPLOAD_FAILED",
        `S3 presigned part upload failed (${res.status})`,
        false
      );
    }
    const etag = res.headers.get("ETag") ?? res.headers.get("etag") ?? `"part-uploaded"`;
    return etag.replace(/^"+|"+$/g, "");
  }

  async completeUpload(
    sessionId: string,
    req: CompleteUploadRequest
  ): Promise<AssetVersionDto> {
    return this.request<AssetVersionDto>(`/uploads/${encodeURIComponent(sessionId)}/complete`, {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  // ---------------------------------------------------------------------------
  // Domain 15: Audit Hash Chain Verification
  // ---------------------------------------------------------------------------

  async verifyAuditChain(): Promise<AuditChainVerificationDto> {
    return this.request<AuditChainVerificationDto>("/audit-logs/verify", {
      method: "GET",
    });
  }
}

export const apiClient = new TesseraApiClient();
