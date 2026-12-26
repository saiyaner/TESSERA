import type {
  ApiErrorResponse,
  ApproveReleaseRequest,
  AssetVersionDto,
  AuditChainVerificationDto,
  AuditLogDto,
  BoundedBudgetOverrideRequest,
  BranchDto,
  BranchSnapshotResponse,
  CompleteUploadRequest,
  CreateAnnotationRequest,
  CreateBranchRequest,
  CreateGuestShareLinkRequest,
  CreateMergeRequest,
  CreateOrganizationRequest,
  CreateSceneRequest,
  CreateWorkspaceRequest,
  GuestReviewBootstrapDto,
  GuestShareLinkDto,
  InitiateUploadRequest,
  InitiateUploadResponse,
  IssueWsTicketRequest,
  IssueWsTicketResponse,
  LoginRequest,
  LoginResponse,
  MergeRequestDto,
  MfaEnrollResponse,
  MfaVerifyRequest,
  OrganizationDto,
  OrgRole,
  PasswordResetCompleteRequest,
  PasswordResetCompleteResponse,
  PasswordResetRequest,
  PasswordResetResponse,
  PasswordResetTokenValidatedResponse,
  PasswordResetVerifyRequest,
  RefreshTokenResponse,
  RegisterRequest,
  ReleaseApprovalDto,
  ReleaseGateEvaluationDto,
  ResolveMergeRequest,
  SceneDto,
  SessionListResponse,
  SessionRevokeResponse,
  SetActiveAssetVersionRequest,
  SpatialAnnotationDto,
  UpdateAnnotationRequest,
  UpdateSceneRequest,
  UpdateWorkspaceRoleRequest,
  WorkspaceDto,
  WorkspaceMemberDto,
} from "../types/protocol";

export interface WorkspaceMemberRecord extends WorkspaceMemberDto {
  email?: string;
  display_name?: string;
  displayName?: string;
  org_role?: OrgRole;
}

const AUTH_REFRESH_LOCK_NAME = "tessera_auth_refresh";
const AUTH_BROADCAST_CHANNEL = "tessera_auth";
const TOKEN_SHARE_FRESH_MS = 15_000;
const UPLOAD_TIMEOUT_MS = 60_000;
const UPLOAD_MAX_ATTEMPTS = 3;

interface AuthBroadcastMessage {
  type: "access-token";
  token: string;
  at: number;
}

interface LockManagerLike {
  request<T>(
    name: string,
    options: { mode?: "exclusive" | "shared" },
    callback: () => Promise<T>
  ): Promise<T>;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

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
  private onAuthLost: (() => void) | null = null;
  private authLostNotified = false;
  private authChannel: BroadcastChannel | null = null;
  private lastBroadcastToken: string | null = null;
  private lastBroadcastAt = 0;

  getAccessToken(): string | null {
    return this.accessToken;
  }

  setAccessToken(token: string | null): void {
    this.accessToken = token;
    if (token) {
      this.authLostNotified = false;
    }
  }

  /**
   * Registers a listener invoked when a rotating refresh attempt fails after a 401,
   * so `useAuthStore` exits live mode instead of silently falling back to fixtures.
   */
  setOnAuthLost(callback: (() => void) | null): void {
    this.onAuthLost = callback;
  }

  private notifyAuthLost(): void {
    if (this.authLostNotified) return;
    this.authLostNotified = true;
    try {
      this.onAuthLost?.();
    } catch {
      // Never let an auth listener exception break request cleanup.
    }
  }

  private ensureAuthChannel(): BroadcastChannel | null {
    if (this.authChannel) return this.authChannel;
    if (typeof BroadcastChannel === "undefined") {
      return null;
    }
    try {
      const channel = new BroadcastChannel(AUTH_BROADCAST_CHANNEL);
      channel.onmessage = (event: MessageEvent) => {
        const msg = event.data as Partial<AuthBroadcastMessage> | null;
        if (
          msg &&
          msg.type === "access-token" &&
          typeof msg.token === "string" &&
          msg.token.length > 0
        ) {
          this.accessToken = msg.token;
          this.authLostNotified = false;
          this.lastBroadcastToken = msg.token;
          this.lastBroadcastAt = typeof msg.at === "number" ? msg.at : Date.now();
        }
      };
      // Node's BroadcastChannel exposes unref(); avoid keeping test processes alive.
      const maybeUnref = (channel as unknown as { unref?: () => void }).unref;
      if (typeof maybeUnref === "function") {
        maybeUnref.call(channel);
      }
      this.authChannel = channel;
      return channel;
    } catch {
      return null;
    }
  }

  private broadcastAccessToken(token: string): void {
    const at = Date.now();
    this.lastBroadcastToken = token;
    this.lastBroadcastAt = at;
    const channel = this.ensureAuthChannel();
    if (!channel) return;
    try {
      const msg: AuthBroadcastMessage = { type: "access-token", token, at };
      channel.postMessage(msg);
    } catch {
      // Cross-tab token sharing is best-effort; lock serialization still protects refresh.
    }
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
    const tokenAtRequest = this.accessToken;
    if (tokenAtRequest) {
      headers.set("Authorization", `Bearer ${tokenAtRequest}`);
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
      const refreshed = await this.refreshAccessToken(tokenAtRequest);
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

    if (response.status === 204 || response.status === 205) {
      return undefined as T;
    }
    if (response.headers.get("content-length") === "0") {
      try {
        await response.text();
      } catch {
        // Ignore empty-body read failures.
      }
      return undefined as T;
    }
    const rawText = await response.text();
    if (!rawText || rawText.trim().length === 0) {
      return undefined as T;
    }
    try {
      return JSON.parse(rawText) as T;
    } catch {
      throw new ApiClientError(
        response.status,
        "ERR_INVALID_JSON",
        "Server returned a malformed JSON response body",
        false
      );
    }
  }

  async refreshAccessToken(failedToken?: string | null): Promise<string | null> {
    if (this.refreshPromise) return this.refreshPromise;
    this.refreshPromise = (async () => {
      const performRefresh = async (): Promise<string | null> => {
        // Another tab may have already rotated and broadcast a fresh token while
        // this tab waited on the exclusive cross-tab lock.
        if (failedToken !== undefined && this.accessToken && this.accessToken !== failedToken) {
          this.authLostNotified = false;
          return this.accessToken;
        }
        if (
          failedToken === undefined &&
          this.accessToken &&
          this.lastBroadcastToken === this.accessToken &&
          Date.now() - this.lastBroadcastAt < TOKEN_SHARE_FRESH_MS
        ) {
          return this.accessToken;
        }
        try {
          const res = await this.request<RefreshTokenResponse>(
            "/auth/refresh",
            { method: "POST" },
            false
          );
          this.accessToken = res.access_token;
          this.authLostNotified = false;
          this.broadcastAccessToken(res.access_token);
          return res.access_token;
        } catch {
          this.accessToken = null;
          this.notifyAuthLost();
          return null;
        }
      };

      try {
        const locks =
          typeof navigator !== "undefined"
            ? (navigator as Navigator & { locks?: LockManagerLike }).locks
            : undefined;
        if (locks && typeof locks.request === "function") {
          return await locks.request(AUTH_REFRESH_LOCK_NAME, { mode: "exclusive" }, performRefresh);
        }
        return await performRefresh();
      } catch {
        this.accessToken = null;
        this.notifyAuthLost();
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
    this.setAccessToken(res.access_token);
    return res;
  }

  async login(req: LoginRequest): Promise<LoginResponse> {
    const res = await this.request<LoginResponse>("/auth/login", {
      method: "POST",
      body: JSON.stringify(req),
    });
    this.setAccessToken(res.access_token);
    return res;
  }

  async logoutSession(): Promise<SessionRevokeResponse> {
    return this.request<SessionRevokeResponse>("/auth/sessions", {
      method: "DELETE",
      credentials: "include",
    });
  }

  async listSessions(): Promise<SessionListResponse> {
    return this.request<SessionListResponse>("/auth/sessions", { method: "GET" });
  }

  async revokeSessionById(sessionId: string): Promise<SessionRevokeResponse> {
    return this.request<SessionRevokeResponse>(
      `/auth/sessions/${encodeURIComponent(sessionId)}`,
      { method: "DELETE" }
    );
  }

  async requestPasswordReset(email: string): Promise<PasswordResetResponse> {
    const body: PasswordResetRequest = { email };
    return this.request<PasswordResetResponse>(
      "/auth/password-reset/request",
      {
        method: "POST",
        body: JSON.stringify(body),
      },
      false
    );
  }

  async verifyPasswordReset(token: string): Promise<PasswordResetTokenValidatedResponse> {
    const body: PasswordResetVerifyRequest = { token };
    return this.request<PasswordResetTokenValidatedResponse>(
      "/auth/password-reset/verify",
      {
        method: "POST",
        body: JSON.stringify(body),
      },
      false
    );
  }

  async completePasswordReset(
    token: string,
    newPassword: string
  ): Promise<PasswordResetCompleteResponse> {
    const body: PasswordResetCompleteRequest = { token, new_password: newPassword };
    return this.request<PasswordResetCompleteResponse>(
      "/auth/password-reset/complete",
      {
        method: "POST",
        body: JSON.stringify(body),
      },
      false
    );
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
    req: ApproveReleaseRequest & { expected_branch_sequence?: number }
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

  async listWorkspaceMembers(workspaceId: string): Promise<WorkspaceMemberRecord[]> {
    const res = await this.request<
      WorkspaceMemberRecord[] | { members?: WorkspaceMemberRecord[] }
    >(`/workspaces/${encodeURIComponent(workspaceId)}/members`, { method: "GET" });
    if (Array.isArray(res)) return res;
    return res?.members ?? [];
  }

  async updateWorkspaceMember(
    workspaceId: string,
    memberId: string,
    req: UpdateWorkspaceRoleRequest
  ): Promise<WorkspaceMemberRecord | null> {
    const res = await this.request<
      WorkspaceMemberRecord | { member?: WorkspaceMemberRecord } | null
    >(
      `/workspaces/${encodeURIComponent(workspaceId)}/members/${encodeURIComponent(memberId)}`,
      {
        method: "PATCH",
        body: JSON.stringify(req),
      }
    );
    if (!res) return null;
    if ("member" in res && res.member) return res.member;
    return res as WorkspaceMemberRecord;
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

  async updateScene(sceneId: string, req: UpdateSceneRequest): Promise<SceneDto> {
    return this.request<SceneDto>(`/scenes/${encodeURIComponent(sceneId)}`, {
      method: "PATCH",
      body: JSON.stringify(req),
    });
  }

  async deleteScene(sceneId: string): Promise<void> {
    return this.request<void>(`/scenes/${encodeURIComponent(sceneId)}`, {
      method: "DELETE",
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

  async getBranchSnapshot(branchId: string): Promise<BranchSnapshotResponse> {
    return this.request<BranchSnapshotResponse>(
      `/branches/${encodeURIComponent(branchId)}/snapshot`,
      { method: "GET" }
    );
  }

  async setBranchActiveAsset(
    branchId: string,
    req: SetActiveAssetVersionRequest
  ): Promise<BranchDto> {
    return this.request<BranchDto>(
      `/branches/${encodeURIComponent(branchId)}/active-asset`,
      {
        method: "PATCH",
        body: JSON.stringify(req),
      }
    );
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

  async updateAnnotation(
    annotationId: string,
    req: UpdateAnnotationRequest
  ): Promise<SpatialAnnotationDto> {
    return this.request<SpatialAnnotationDto>(
      `/annotations/${encodeURIComponent(annotationId)}`,
      {
        method: "PATCH",
        body: JSON.stringify(req),
      }
    );
  }

  // ---------------------------------------------------------------------------
  // Domain 10 & 13: 3-Way Merge Requests & Guest Share Links
  // ---------------------------------------------------------------------------

  async listMergeRequests(sceneId?: string): Promise<MergeRequestDto[]> {
    const qs = sceneId ? `?scene_id=${encodeURIComponent(sceneId)}` : "";
    return this.request<MergeRequestDto[]>(`/merge-requests${qs}`, { method: "GET" });
  }

  async createMergeRequest(req: CreateMergeRequest): Promise<MergeRequestDto> {
    return this.request<MergeRequestDto>("/merge-requests", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async mergeBranch(mergeRequestId: string, req: ResolveMergeRequest): Promise<MergeRequestDto> {
    return this.request<MergeRequestDto>(
      `/merge-requests/${encodeURIComponent(mergeRequestId)}/merge`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
  }

  async listGuestLinks(branchId: string): Promise<GuestShareLinkDto[]> {
    const res = await this.request<
      | GuestShareLinkDto[]
      | { guest_links?: GuestShareLinkDto[]; links?: GuestShareLinkDto[] }
    >(`/branches/${encodeURIComponent(branchId)}/guest-links`, { method: "GET" });
    if (Array.isArray(res)) return res;
    return res?.guest_links ?? res?.links ?? [];
  }

  async createGuestLink(
    branchId: string,
    req: CreateGuestShareLinkRequest
  ): Promise<{ raw_token: string; link: GuestShareLinkDto }> {
    return this.request<{ raw_token: string; link: GuestShareLinkDto }>(
      `/branches/${encodeURIComponent(branchId)}/guest-links`,
      {
        method: "POST",
        body: JSON.stringify(req),
      }
    );
  }

  async revokeGuestLink(linkId: string): Promise<void> {
    return this.request<void>(`/guest-links/${encodeURIComponent(linkId)}`, {
      method: "DELETE",
    });
  }

  async redeemGuestLink(rawToken: string): Promise<GuestReviewBootstrapDto> {
    const encodedToken = encodeURIComponent(rawToken);
    return this.request<GuestReviewBootstrapDto>(
      `/guest-reviews/${encodedToken}`,
      { method: "GET" },
      false
    );
  }

  async createGuestAnnotation(
    rawToken: string,
    payload: {
      body: string;
      position?: [number, number, number];
      anchor_node_path?: string;
      author_label?: string;
    }
  ): Promise<SpatialAnnotationDto> {
    const encodedToken = encodeURIComponent(rawToken);
    const res = await this.request<
      SpatialAnnotationDto | { annotation?: SpatialAnnotationDto }
    >(
      `/guest-reviews/${encodedToken}/annotations`,
      {
        method: "POST",
        body: JSON.stringify(payload),
      },
      false
    );
    if (res && typeof res === "object" && "annotation" in res && res.annotation) {
      return res.annotation;
    }
    return res as SpatialAnnotationDto;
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

  async uploadPresignedPart(
    presignedUrl: string,
    chunk: Uint8Array,
    optionsOrSignal: { signal?: AbortSignal; maxAttempts?: number } | AbortSignal = {}
  ): Promise<string> {
    const options =
      optionsOrSignal &&
      typeof optionsOrSignal === "object" &&
      "aborted" in optionsOrSignal
        ? { signal: optionsOrSignal as AbortSignal }
        : ((optionsOrSignal as { signal?: AbortSignal; maxAttempts?: number } | null | undefined) ??
          {});
    const maxAttempts = Math.max(
      1,
      Math.min(5, Math.floor(options.maxAttempts ?? UPLOAD_MAX_ATTEMPTS))
    );
    const externalSignal = options.signal;
    const abortedError = () =>
      new ApiClientError(0, "ERR_UPLOAD_ABORTED", "Presigned part upload aborted", true);

    if (externalSignal?.aborted) throw abortedError();

    const body = new Blob([
      chunk.buffer.slice(chunk.byteOffset, chunk.byteOffset + chunk.byteLength) as ArrayBuffer,
    ]);
    let lastError: ApiClientError | null = null;

    for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
      if (externalSignal?.aborted) throw abortedError();

      const controller = new AbortController();
      let timedOut = false;
      const onExternalAbort = () => controller.abort();
      if (externalSignal) {
        externalSignal.addEventListener("abort", onExternalAbort, { once: true });
      }
      const timer = setTimeout(() => {
        timedOut = true;
        controller.abort();
      }, UPLOAD_TIMEOUT_MS);

      let res: Response | null = null;
      try {
        res = await fetch(presignedUrl, {
          method: "PUT",
          body,
          signal: controller.signal,
        });
      } catch (err) {
        if (externalSignal?.aborted) throw abortedError();
        const message = timedOut
          ? "Presigned part upload timed out after 60s"
          : err instanceof Error
            ? err.message
            : "Network error during presigned part upload";
        lastError = new ApiClientError(
          0,
          timedOut ? "ERR_S3_PART_UPLOAD_TIMEOUT" : "ERR_S3_PART_UPLOAD_FAILED",
          message,
          true
        );
      } finally {
        clearTimeout(timer);
        if (externalSignal) {
          externalSignal.removeEventListener("abort", onExternalAbort);
        }
      }

      if (!res) {
        if (attempt < maxAttempts) {
          await delay(Math.min(2000, 100 * 2 ** (attempt - 1)));
          continue;
        }
        throw lastError ?? new ApiClientError(0, "ERR_S3_PART_UPLOAD_FAILED", "Presigned part upload failed", true);
      }

      if (res.ok) {
        const etag = res.headers.get("ETag") ?? res.headers.get("etag");
        if (!etag || etag.trim().length === 0) {
          throw new ApiClientError(
            res.status,
            "ERR_S3_PART_ETAG_MISSING",
            "S3 presigned part upload response did not include an ETag header",
            false
          );
        }
        return etag.replace(/^"+|"+$/g, "").trim();
      }

      const status = res.status;
      if ((status >= 500 || status === 429) && attempt < maxAttempts) {
        try {
          await res.body?.cancel();
        } catch {
          // Ignore body cancel errors before retry.
        }
        lastError = new ApiClientError(
          status,
          "ERR_S3_PART_UPLOAD_FAILED",
          `S3 presigned part upload failed (${status}); retrying`,
          false
        );
        await delay(Math.min(2000, 100 * 2 ** (attempt - 1)));
        continue;
      }

      throw new ApiClientError(
        status,
        "ERR_S3_PART_UPLOAD_FAILED",
        `S3 presigned part upload failed (${status})`,
        false
      );
    }

    throw lastError ?? new ApiClientError(0, "ERR_S3_PART_UPLOAD_FAILED", "Presigned part upload failed", true);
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
  // Domain 15: Audit Hash Chain Verification & Ledger
  // ---------------------------------------------------------------------------

  async listAuditLogs(): Promise<AuditLogDto[]> {
    return this.request<AuditLogDto[]>("/audit-logs", {
      method: "GET",
    });
  }

  async verifyAuditChain(): Promise<AuditChainVerificationDto> {
    return this.request<AuditChainVerificationDto>("/audit-logs/verify", {
      method: "GET",
    });
  }
}

export const apiClient = new TesseraApiClient();
