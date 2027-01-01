import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  ApiError,
  completeUpload,
  createUploadSession,
  getUploadSession,
  putChunk,
  type FileEntry,
} from "./api/client";
import { CHUNK_SIZE_BYTES, uploadFile, UploadError } from "./uploader";

vi.mock("./api/client", async () => {
  const actual = await vi.importActual<typeof import("./api/client")>("./api/client");
  return {
    ...actual,
    completeUpload: vi.fn(),
    createUploadSession: vi.fn(),
    getUploadSession: vi.fn(),
    issueDownloadTicket: vi.fn(),
    putChunk: vi.fn(),
  };
});

const result: FileEntry = {
  id: "file-1",
  name: "big.bin",
  sizeBytes: 3,
  sha256: "a".repeat(64),
  mimeType: "application/octet-stream",
  createdAt: "2027-01-01T00:00:00Z",
};

function makeFile(size: number, name = "big.bin") {
  return new File([new Uint8Array(size)], name, { type: "application/octet-stream" });
}

describe("chunked uploader", () => {
  beforeEach(() => {
    vi.mocked(createUploadSession).mockResolvedValue({
      uploadId: "upload-1",
      chunkSizeBytes: CHUNK_SIZE_BYTES,
      expiresAt: "2027-01-02T00:00:00Z",
    });
    vi.mocked(getUploadSession).mockResolvedValue({
      uploadId: "upload-1",
      chunkSizeBytes: CHUNK_SIZE_BYTES,
      expiresAt: "2027-01-02T00:00:00Z",
      status: "active",
      filename: "big.bin",
      mimeType: "application/octet-stream",
      sizeBytes: CHUNK_SIZE_BYTES,
      expectedSha256: "a".repeat(64),
      receivedChunks: [],
      file: null,
    });
    vi.mocked(putChunk).mockResolvedValue(undefined);
    vi.mocked(completeUpload).mockResolvedValue(result);
  });

  it("hashes and uploads a small file", async () => {
    const progress = vi.fn();
    const stage = vi.fn();
    const file = makeFile(3);
    await expect(uploadFile(file, progress, stage)).resolves.toEqual(result);
    expect(createUploadSession).toHaveBeenCalledWith(
      expect.objectContaining({ filename: "big.bin", sizeBytes: 3 }),
    );
    expect(putChunk).toHaveBeenCalledOnce();
    expect(completeUpload).toHaveBeenCalledWith("upload-1");
    expect(progress).toHaveBeenCalledWith(100);
    expect(stage).toHaveBeenCalledWith("finalizing");
  });

  it("keeps at most three chunk requests in flight", async () => {
    let active = 0;
    let maximum = 0;
    vi.mocked(putChunk).mockImplementation(async (_id, _input, onProgress) => {
      active += 1;
      maximum = Math.max(maximum, active);
      onProgress(CHUNK_SIZE_BYTES);
      await new Promise((resolve) => setTimeout(resolve, 1));
      active -= 1;
    });
    await uploadFile(makeFile(CHUNK_SIZE_BYTES * 3), vi.fn());
    expect(maximum).toBeLessThanOrEqual(3);
    expect(putChunk).toHaveBeenCalledTimes(3);
  });

  it("retries transient failures with backoff", async () => {
    vi.mocked(putChunk)
      .mockRejectedValueOnce(new ApiError("temporary", 500, "server_error"))
      .mockResolvedValue(undefined);
    const retryDelay = vi.fn().mockResolvedValue(undefined);
    await uploadFile(makeFile(3), vi.fn(), undefined, { retryDelay });
    expect(putChunk).toHaveBeenCalledTimes(2);
    expect(retryDelay).toHaveBeenCalledWith(100);
  });

  it("does not retry deterministic authorization failures", async () => {
    vi.mocked(putChunk).mockRejectedValue(new ApiError("read only", 403, "forbidden"));
    await expect(uploadFile(makeFile(3), vi.fn())).rejects.toBeInstanceOf(UploadError);
    expect(putChunk).toHaveBeenCalledOnce();
  });

  it("resumes only missing chunks", async () => {
    const file = makeFile(CHUNK_SIZE_BYTES + 1);
    let secondHash = "";
    vi.mocked(putChunk).mockImplementation((_id, input) => {
      if (input.offset === CHUNK_SIZE_BYTES) secondHash = input.sha256;
      if (input.offset === 0) return Promise.reject(new ApiError("offline", 0, "network_error"));
      return Promise.resolve();
    });
    await expect(uploadFile(file, vi.fn())).rejects.toMatchObject({ uploadId: "upload-1" });

    vi.mocked(putChunk).mockClear();
    vi.mocked(putChunk).mockResolvedValue(undefined);
    vi.mocked(getUploadSession).mockResolvedValue({
      uploadId: "upload-1",
      chunkSizeBytes: CHUNK_SIZE_BYTES,
      expiresAt: "2027-01-02T00:00:00Z",
      status: "active",
      filename: "big.bin",
      mimeType: "application/octet-stream",
      sizeBytes: CHUNK_SIZE_BYTES + 1,
      expectedSha256: "a".repeat(64),
      receivedChunks: [{ offset: CHUNK_SIZE_BYTES, sizeBytes: 1, sha256: secondHash }],
      file: null,
    });
    await uploadFile(file, vi.fn(), undefined, { resume: { uploadId: "upload-1" } });
    expect(putChunk).toHaveBeenCalledTimes(1);
    expect(putChunk).toHaveBeenCalledWith(
      "upload-1",
      expect.objectContaining({ offset: 0 }),
      expect.any(Function),
    );
  });

  it("returns an already completed file without re-uploading", async () => {
    vi.mocked(getUploadSession).mockResolvedValue({
      uploadId: "upload-1",
      chunkSizeBytes: CHUNK_SIZE_BYTES,
      expiresAt: "2027-01-02T00:00:00Z",
      status: "completed",
      filename: "big.bin",
      mimeType: "application/octet-stream",
      sizeBytes: 3,
      expectedSha256: "a".repeat(64),
      receivedChunks: [],
      file: result,
    });
    await expect(
      uploadFile(makeFile(3), vi.fn(), undefined, { resume: { uploadId: "upload-1" } }),
    ).resolves.toEqual(result);
    expect(putChunk).not.toHaveBeenCalled();
    expect(completeUpload).not.toHaveBeenCalled();
  });

  it("completes an empty file without chunks", async () => {
    const progress = vi.fn();
    await uploadFile(makeFile(0), progress);
    expect(putChunk).not.toHaveBeenCalled();
    expect(completeUpload).toHaveBeenCalledWith("upload-1");
    expect(progress).toHaveBeenCalledWith(100);
  });
});
