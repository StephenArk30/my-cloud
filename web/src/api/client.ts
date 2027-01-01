export interface User {
  id: string;
  username: string;
}

export interface FileEntry {
  id: string;
  name: string;
  sizeBytes: number;
  sha256: string;
  mimeType: string;
  createdAt: string;
}

export interface FileListResponse {
  files: FileEntry[];
  nextCursor: string | null;
}

export interface NodeStatus {
  clusterId: string;
  epoch: number;
  role: "primary" | "replica";
  appliedSeq: number;
  primarySeq: number;
  lagSeq: number;
  lastSyncAt: string | null;
  lastError: string | null;
}

export class ApiError extends Error {
  constructor(
    message: string,
    public readonly status: number,
    public readonly code: string,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

let token: string | null = null;
let onUnauthorized: (() => void) | undefined;

export function setToken(value: string | null) {
  token = value;
}

export function setUnauthorizedHandler(handler: (() => void) | undefined) {
  onUnauthorized = handler;
}

export async function login(username: string, password: string) {
  const result = await request<{ token: string; user: User }>("/api/v1/auth/login", {
    method: "POST",
    body: JSON.stringify({ username, password }),
  });
  token = result.token;
  return result;
}

export async function logout() {
  try {
    await request<undefined>("/api/v1/auth/logout", { method: "POST" });
  } finally {
    token = null;
  }
}

export function getSession() {
  return request<{ user: User }>("/api/v1/auth/session");
}

export function listFiles(cursor?: string) {
  const query = new URLSearchParams({ limit: "100" });
  if (cursor) query.set("cursor", cursor);
  return request<FileListResponse>(`/api/v1/files?${query.toString()}`);
}

export interface UploadSession {
  uploadId: string;
  chunkSizeBytes: number;
  expiresAt: string;
}

export interface ReceivedChunk {
  offset: number;
  sizeBytes: number;
  sha256: string;
}

export interface UploadStatus extends UploadSession {
  status: string;
  filename: string;
  mimeType: string;
  sizeBytes: number;
  expectedSha256: string;
  receivedChunks: ReceivedChunk[];
  file: FileEntry | null;
}

export interface DownloadTicket {
  ticketId: string;
  downloadUrl: string;
  expiresAt: string;
}

export function createUploadSession(input: {
  filename: string;
  mimeType: string;
  sizeBytes: number;
  expectedSha256: string;
}) {
  return request<UploadSession>("/api/v1/uploads", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

export function getUploadSession(uploadId: string) {
  return request<UploadStatus>(`/api/v1/uploads/${uploadId}`);
}

export function completeUpload(uploadId: string) {
  return request<FileEntry>(`/api/v1/uploads/${uploadId}/complete`, { method: "POST" });
}

export function issueDownloadTicket(fileId: string) {
  return request<DownloadTicket>(`/api/v1/files/${fileId}/download-ticket`, { method: "POST" });
}

export function putChunk(
  uploadId: string,
  input: { offset: number; sha256: string; blob: Blob },
  onProgress: (loaded: number) => void,
) {
  return new Promise<void>((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", `/api/v1/uploads/${uploadId}/chunks`);
    xhr.timeout = 60_000;
    if (token) xhr.setRequestHeader("Authorization", `Bearer ${token}`);
    xhr.setRequestHeader("Content-Type", "application/octet-stream");
    xhr.setRequestHeader("X-Chunk-Offset", input.offset.toString());
    xhr.setRequestHeader("X-Chunk-Size", input.blob.size.toString());
    xhr.setRequestHeader("X-Chunk-SHA256", input.sha256);
    xhr.upload.addEventListener("progress", (event) => {
      if (event.lengthComputable) onProgress(event.loaded);
    });
    xhr.addEventListener("load", () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve();
      } else {
        reject(errorFromResponse(xhr.status, xhr.responseText));
        if (xhr.status === 401) onUnauthorized?.();
      }
    });
    xhr.addEventListener("error", () => {
      reject(new ApiError("Network error", 0, "network_error"));
    });
    xhr.addEventListener("timeout", () => {
      reject(new ApiError("Chunk upload timed out", 408, "timeout"));
    });
    xhr.send(input.blob);
  });
}

export function uploadFile(file: File, onProgress: (percent: number) => void) {
  return new Promise<FileEntry>((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("POST", "/api/v1/files");
    if (token) xhr.setRequestHeader("Authorization", `Bearer ${token}`);
    xhr.upload.addEventListener("progress", (event) => {
      if (event.lengthComputable) onProgress(Math.round((event.loaded / event.total) * 100));
    });
    xhr.addEventListener("load", () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        try {
          resolve(JSON.parse(xhr.responseText) as FileEntry);
        } catch {
          reject(new ApiError("Invalid server response", xhr.status, "invalid_response"));
        }
      } else {
        reject(errorFromResponse(xhr.status, xhr.responseText));
        if (xhr.status === 401) onUnauthorized?.();
      }
    });
    xhr.addEventListener("error", () => {
      reject(new ApiError("Network error", 0, "network_error"));
    });
    const data = new FormData();
    data.append("file", file, file.name);
    xhr.send(data);
  });
}

export async function downloadFile(file: FileEntry) {
  const response = await fetch(`/api/v1/files/${file.id}/content`, {
    headers: authHeaders(),
  });
  if (!response.ok) {
    if (response.status === 401) onUnauthorized?.();
    throw await responseError(response);
  }
  return response.blob();
}

export function deleteFile(id: string) {
  return request<undefined>(`/api/v1/files/${id}`, { method: "DELETE" });
}

export function getNodeStatus() {
  return request<NodeStatus>("/api/v1/node/status");
}

export function promoteNode(status: NodeStatus, promotionToken: string) {
  return request<NodeStatus>("/api/v1/node/promote", {
    method: "POST",
    headers: { "x-promotion-token": promotionToken },
    body: JSON.stringify({
      clusterId: status.clusterId,
      epoch: status.epoch,
      confirmation: `promote:${status.clusterId}:${status.epoch.toString()}`,
    }),
  });
}

function authHeaders(): HeadersInit {
  const headers = new Headers();
  if (token) headers.set("Authorization", `Bearer ${token}`);
  return headers;
}

async function request<T>(path: string, options: RequestInit = {}): Promise<T> {
  const headers = new Headers(options.headers);
  if (options.body && !headers.has("Content-Type")) headers.set("Content-Type", "application/json");
  const currentToken = token;
  if (currentToken) headers.set("Authorization", `Bearer ${currentToken}`);
  const response = await fetch(path, { ...options, headers });
  if (!response.ok) {
    if (response.status === 401) onUnauthorized?.();
    throw await responseError(response);
  }
  if (response.status === 204) return undefined as T;
  return (await response.json()) as T;
}

async function responseError(response: Response) {
  return errorFromResponse(response.status, await response.text());
}

function errorFromResponse(status: number, body: string) {
  try {
    const parsed: unknown = JSON.parse(body);
    if (typeof parsed === "object" && parsed !== null && "error" in parsed) {
      const detail = parsed.error;
      if (typeof detail === "object" && detail !== null) {
        const message = "message" in detail ? detail.message : undefined;
        const code = "code" in detail ? detail.code : undefined;
        if (typeof message === "string" && typeof code === "string") {
          return new ApiError(message, status, code);
        }
      }
    }
  } catch {
    // Fall back to a generic HTTP error below.
  }
  return new ApiError(body || `HTTP ${status.toString()}`, status, "http_error");
}
