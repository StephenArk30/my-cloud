import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  ApiError,
  deleteFile,
  downloadFile,
  getNodeStatus,
  getSession,
  listFiles,
  login,
  logout,
  promoteNode,
  setToken,
  setUnauthorizedHandler,
  completeUpload,
  createUploadSession,
  getUploadSession,
  issueDownloadTicket,
  putChunk,
  uploadFile,
  type FileEntry,
  type NodeStatus,
} from "./client";

const user = { id: "user-1", username: "admin" };
const file: FileEntry = {
  id: "file-1",
  name: "file.txt",
  sizeBytes: 5,
  sha256: "a".repeat(64),
  mimeType: "text/plain",
  createdAt: "2026-01-01T00:00:00Z",
};
const node: NodeStatus = {
  clusterId: "cluster-1",
  epoch: 2,
  role: "replica",
  appliedSeq: 2,
  primarySeq: 2,
  lagSeq: 0,
  lastSyncAt: null,
  lastError: null,
};

function response(status: number, body: unknown = null) {
  const text = body === null ? "" : typeof body === "string" ? body : JSON.stringify(body);
  return {
    ok: status >= 200 && status < 300,
    status,
    json: vi.fn().mockResolvedValue(body),
    text: vi.fn().mockResolvedValue(text),
    blob: vi.fn().mockResolvedValue(new Blob(["downloaded"])),
  } as unknown as Response;
}

const fetchMock = vi.fn<typeof fetch>();

function fetchCall(index: number) {
  const call = fetchMock.mock.calls[index];
  if (!call) throw new Error(`missing fetch call ${index.toString()}`);
  return call;
}

class FakeXMLHttpRequest {
  static latest: FakeXMLHttpRequest | null = null;
  status = 0;
  responseText = "";
  readonly headers: Record<string, string> = {};
  readonly listeners = new Map<string, () => void>();
  progressListener: ((event: ProgressEvent) => void) | undefined;
  readonly upload = {
    addEventListener: (_type: string, listener: (event: ProgressEvent) => void) => {
      this.progressListener = listener;
    },
  };

  constructor() {
    FakeXMLHttpRequest.latest = this;
  }

  open() {}
  setRequestHeader(name: string, value: string) {
    this.headers[name] = value;
  }
  addEventListener(type: string, listener: () => void) {
    this.listeners.set(type, listener);
  }
  send() {}
  emit(type: string) {
    this.listeners.get(type)?.();
  }
}

describe("API client", () => {
  beforeEach(() => {
    setToken(null);
    setUnauthorizedHandler(undefined);
    fetchMock.mockReset();
    FakeXMLHttpRequest.latest = null;
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("XMLHttpRequest", FakeXMLHttpRequest);
  });

  it("logs in and sends the in-memory bearer token", async () => {
    fetchMock
      .mockResolvedValueOnce(response(200, { token: "session-token", user }))
      .mockResolvedValueOnce(response(200, { files: [file], nextCursor: null }));
    await expect(login("admin", "password")).resolves.toEqual({ token: "session-token", user });
    await expect(listFiles("next cursor")).resolves.toEqual({ files: [file], nextCursor: null });
    const [, options] = fetchCall(1);
    expect(new Headers(options?.headers).get("Authorization")).toBe("Bearer session-token");
    expect(fetchCall(1)[0]).toContain("cursor=next+cursor");
  });

  it("supports session, status, deletion and logout requests", async () => {
    setToken("token");
    fetchMock
      .mockResolvedValueOnce(response(200, { user }))
      .mockResolvedValueOnce(response(200, node))
      .mockResolvedValueOnce(response(204))
      .mockResolvedValueOnce(response(204));
    await expect(getSession()).resolves.toEqual({ user });
    await expect(getNodeStatus()).resolves.toEqual(node);
    await expect(deleteFile("file-1")).resolves.toBeUndefined();
    await logout();
    expect(fetchCall(2)[0]).toBe("/api/v1/files/file-1");
    await expect(listFiles()).rejects.toThrow();
  });

  it("binds promotion to cluster and epoch", async () => {
    fetchMock.mockResolvedValue(response(200, { ...node, role: "primary", epoch: 3 }));
    await promoteNode(node, "promotion-secret");
    const [, options] = fetchCall(0);
    expect(new Headers(options?.headers).get("x-promotion-token")).toBe("promotion-secret");
    if (typeof options?.body !== "string") throw new Error("missing JSON body");
    expect(JSON.parse(options.body)).toEqual({
      clusterId: "cluster-1",
      epoch: 2,
      confirmation: "promote:cluster-1:2",
    });
  });

  it("parses structured errors and reports expiry", async () => {
    const expired = vi.fn();
    setUnauthorizedHandler(expired);
    fetchMock.mockResolvedValue(
      response(401, { error: { code: "unauthorized", message: "expired" } }),
    );
    const promise = listFiles();
    await expect(promise).rejects.toMatchObject({
      status: 401,
      code: "unauthorized",
      message: "expired",
    });
    await promise.catch((error: unknown) => {
      expect(error).toBeInstanceOf(ApiError);
    });
    expect(expired).toHaveBeenCalledOnce();
  });

  it("falls back for plain and empty error responses", async () => {
    fetchMock.mockResolvedValueOnce(response(500, "database unavailable"));
    await expect(listFiles()).rejects.toMatchObject({
      message: "database unavailable",
      code: "http_error",
    });
    fetchMock.mockResolvedValueOnce(response(503, { unexpected: true }));
    await expect(listFiles()).rejects.toMatchObject({ code: "http_error" });
    fetchMock.mockResolvedValueOnce(response(503));
    await expect(listFiles()).rejects.toMatchObject({ message: "HTTP 503" });
  });

  it("downloads authenticated blobs", async () => {
    setToken("token");
    fetchMock.mockResolvedValue(response(200));
    const blob = await downloadFile(file);
    expect(blob).toBeInstanceOf(Blob);
    expect(new Headers(fetchCall(0)[1]?.headers).get("Authorization")).toBe("Bearer token");
    fetchMock.mockResolvedValue(
      response(404, { error: { code: "not_found", message: "missing" } }),
    );
    await expect(downloadFile(file)).rejects.toMatchObject({ code: "not_found" });
  });

  it("clears credentials even when logout fails", async () => {
    setToken("token");
    fetchMock.mockResolvedValueOnce(response(500, "failed"));
    await expect(logout()).rejects.toMatchObject({ message: "failed" });
    fetchMock.mockResolvedValueOnce(response(200, { files: [], nextCursor: null }));
    await listFiles();
    expect(new Headers(fetchCall(1)[1]?.headers).has("Authorization")).toBe(false);
  });

  it("supports resumable session and ticket APIs", async () => {
    const session = {
      uploadId: "upload-1",
      chunkSizeBytes: 8 * 1024 * 1024,
      expiresAt: "2027-01-02T00:00:00Z",
    };
    const status = {
      ...session,
      status: "active",
      filename: file.name,
      mimeType: file.mimeType,
      sizeBytes: file.sizeBytes,
      expectedSha256: file.sha256,
      receivedChunks: [],
      file: null,
    };
    const ticket = {
      ticketId: "ticket-1",
      downloadUrl: "/download",
      expiresAt: "2027-01-01T00:05:00Z",
    };
    fetchMock
      .mockResolvedValueOnce(response(201, session))
      .mockResolvedValueOnce(response(200, status))
      .mockResolvedValueOnce(response(201, file))
      .mockResolvedValueOnce(response(200, ticket));
    await expect(
      createUploadSession({
        filename: file.name,
        mimeType: file.mimeType,
        sizeBytes: file.sizeBytes,
        expectedSha256: file.sha256,
      }),
    ).resolves.toEqual(session);
    await expect(getUploadSession("upload-1")).resolves.toEqual(status);
    await expect(completeUpload("upload-1")).resolves.toEqual(file);
    await expect(issueDownloadTicket(file.id)).resolves.toEqual(ticket);
    expect(fetchCall(0)[0]).toBe("/api/v1/uploads");
    expect(fetchCall(1)[0]).toBe("/api/v1/uploads/upload-1");
    expect(fetchCall(2)[0]).toBe("/api/v1/uploads/upload-1/complete");
    expect(fetchCall(3)[0]).toBe(`/api/v1/files/${file.id}/download-ticket`);
  });

  it("uploads raw chunks with integrity headers and progress", async () => {
    setToken("token");
    const onProgress = vi.fn();
    const promise = putChunk(
      "upload-1",
      { offset: 8, sha256: "a".repeat(64), blob: new Blob(["abc"]) },
      onProgress,
    );
    const xhr = FakeXMLHttpRequest.latest;
    if (!xhr) throw new Error("missing XHR");
    xhr.progressListener?.({ lengthComputable: true, loaded: 2, total: 3 } as ProgressEvent);
    xhr.status = 204;
    xhr.emit("load");
    await expect(promise).resolves.toBeUndefined();
    expect(onProgress).toHaveBeenCalledWith(2);
    expect(xhr.headers["X-Chunk-Offset"]).toBe("8");
    expect(xhr.headers["X-Chunk-Size"]).toBe("3");
    expect(xhr.headers["X-Chunk-SHA256"]).toBe("a".repeat(64));
    expect(xhr.headers.Authorization).toBe("Bearer token");
  });

  it("uploads with progress and parses the created file", async () => {
    setToken("token");
    const onProgress = vi.fn();
    const promise = uploadFile(new File(["hello"], "hello.txt"), onProgress);
    const xhr = FakeXMLHttpRequest.latest;
    if (!xhr) throw new Error("missing XHR");
    xhr.progressListener?.({ lengthComputable: true, loaded: 2, total: 4 } as ProgressEvent);
    xhr.status = 201;
    xhr.responseText = JSON.stringify(file);
    xhr.emit("load");
    await expect(promise).resolves.toEqual(file);
    expect(onProgress).toHaveBeenCalledWith(50);
    expect(xhr.headers.Authorization).toBe("Bearer token");
  });

  it("handles upload protocol and network errors", async () => {
    const expired = vi.fn();
    setUnauthorizedHandler(expired);
    const promise = uploadFile(new File(["hello"], "hello.txt"), vi.fn());
    const xhr = FakeXMLHttpRequest.latest;
    if (!xhr) throw new Error("missing XHR");
    xhr.status = 401;
    xhr.responseText = JSON.stringify({ error: { code: "unauthorized", message: "expired" } });
    xhr.emit("load");
    await expect(promise).rejects.toMatchObject({ code: "unauthorized" });
    expect(expired).toHaveBeenCalledOnce();

    const invalid = uploadFile(new File(["hello"], "hello.txt"), vi.fn());
    const invalidXhr = FakeXMLHttpRequest.latest;
    if (!invalidXhr) throw new Error("missing XHR");
    invalidXhr.status = 201;
    invalidXhr.responseText = "not json";
    invalidXhr.emit("load");
    await expect(invalid).rejects.toMatchObject({ code: "invalid_response" });

    const network = uploadFile(new File(["hello"], "hello.txt"), vi.fn());
    const networkXhr = FakeXMLHttpRequest.latest;
    if (!networkXhr) throw new Error("missing XHR");
    networkXhr.emit("error");
    await expect(network).rejects.toMatchObject({ code: "network_error" });
  });
});
