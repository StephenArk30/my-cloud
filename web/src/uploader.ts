import { createSHA256 } from "hash-wasm";
import {
  ApiError,
  completeUpload,
  createUploadSession,
  getUploadSession,
  putChunk,
  type FileEntry,
  type ReceivedChunk,
} from "./api/client";

export const CHUNK_SIZE_BYTES = 8 * 1024 * 1024;
const MAX_ATTEMPTS = 3;
const MAX_WORKERS = 3;

export type UploadStage = "hashing" | "uploading" | "finalizing";
export type ProgressHandler = (percent: number) => void;
export type StageHandler = (stage: UploadStage) => void;

export interface UploadOptions {
  resume?: { uploadId: string };
  retryDelay?: (milliseconds: number) => Promise<void>;
}

export class UploadError extends ApiError {
  constructor(
    message: string,
    status: number,
    code: string,
    public readonly uploadId?: string,
  ) {
    super(message, status, code);
    this.name = "UploadError";
  }
}

interface ChunkPlan {
  offset: number;
  size: number;
  sha256: string;
  blob: Blob;
}

interface PreparedUpload {
  plans: ChunkPlan[];
  expectedSha256: string;
  uploadId?: string;
}

const prepared = new WeakMap<File, PreparedUpload>();

export async function uploadFile(
  file: File,
  onProgress: ProgressHandler,
  onStage: StageHandler = () => undefined,
  options: UploadOptions = {},
): Promise<FileEntry> {
  onStage("hashing");
  const preparation = await prepareFile(file);
  onProgress(0);
  const uploadId = options.resume?.uploadId ?? (await createSession(file, preparation));
  preparation.uploadId = uploadId;
  onStage("uploading");

  if (options.resume) {
    const status = await getUploadSession(uploadId);
    if (status.status === "completed" && status.file) {
      onStage("finalizing");
      onProgress(100);
      prepared.delete(file);
      return status.file;
    }
  }

  const status = options.resume ? await getUploadSession(uploadId) : undefined;
  const received = status?.receivedChunks ?? [];
  const confirmed = new Set(
    preparation.plans.filter((plan) => hasMatchingChunk(plan, received)).map((plan) => plan.offset),
  );
  const missing = preparation.plans.filter((plan) => !confirmed.has(plan.offset));
  let confirmedBytes = preparation.plans
    .filter((plan) => confirmed.has(plan.offset))
    .reduce((total, plan) => total + plan.size, 0);
  const inflight = new Map<number, number>();
  const emit = () => {
    if (file.size === 0) {
      onProgress(100);
      return;
    }
    const active = [...inflight.values()].reduce((total, value) => total + value, 0);
    onProgress(Math.min(99, Math.round(((confirmedBytes + active) / file.size) * 100)));
  };
  emit();

  const retryDelay = options.retryDelay ?? defaultDelay;
  const putWithRetry = async (plan: ChunkPlan) => {
    for (let attempt = 1; attempt <= MAX_ATTEMPTS; attempt += 1) {
      inflight.set(plan.offset, 0);
      emit();
      try {
        await putChunk(
          uploadId,
          { offset: plan.offset, sha256: plan.sha256, blob: plan.blob },
          (loaded) => {
            inflight.set(plan.offset, loaded);
            emit();
          },
        );
        confirmedBytes += plan.size;
        inflight.delete(plan.offset);
        emit();
        return;
      } catch (error) {
        if (attempt === MAX_ATTEMPTS || !isRetryable(error)) {
          throw error;
        }
        await retryDelay(100 * 2 ** (attempt - 1));
      }
    }
  };

  let cursor = 0;
  let stopped = false;
  let failure: unknown;
  const worker = async () => {
    while (!stopped) {
      const plan = missing[cursor];
      cursor += 1;
      if (!plan) return;
      try {
        await putWithRetry(plan);
      } catch (error) {
        if (failure === undefined) failure = error;
        stopped = true;
      }
    }
  };
  const workerCount = Math.min(MAX_WORKERS, missing.length);
  await Promise.all(Array.from({ length: workerCount }, () => worker()));
  if (failure !== undefined) throw wrapError(failure, uploadId);

  onStage("finalizing");
  const fileEntry = await completeWithRetry(uploadId, retryDelay);
  onProgress(100);
  prepared.delete(file);
  return fileEntry;
}

async function prepareFile(file: File): Promise<PreparedUpload> {
  const cached = prepared.get(file);
  if (cached) return cached;
  const wholeHasher = await createSHA256();
  const plans: ChunkPlan[] = [];
  for (let offset = 0; offset < file.size; offset += CHUNK_SIZE_BYTES) {
    const end = Math.min(offset + CHUNK_SIZE_BYTES, file.size);
    const blob = file.slice(offset, end);
    const bytes = new Uint8Array(await blob.arrayBuffer());
    wholeHasher.update(bytes);
    const chunkHasher = await createSHA256();
    chunkHasher.update(bytes);
    plans.push({ offset, size: bytes.length, sha256: chunkHasher.digest("hex"), blob });
  }
  const preparation: PreparedUpload = {
    plans,
    expectedSha256: wholeHasher.digest("hex"),
  };
  prepared.set(file, preparation);
  return preparation;
}

async function createSession(file: File, preparation: PreparedUpload) {
  const session = await createUploadSession({
    filename: file.name,
    mimeType: file.type || "application/octet-stream",
    sizeBytes: file.size,
    expectedSha256: preparation.expectedSha256,
  });
  return session.uploadId;
}

function hasMatchingChunk(plan: ChunkPlan, received: ReceivedChunk[]) {
  return received.some(
    (chunk) =>
      chunk.offset === plan.offset && chunk.sizeBytes === plan.size && chunk.sha256 === plan.sha256,
  );
}

async function completeWithRetry(
  uploadId: string,
  retryDelay: (milliseconds: number) => Promise<void>,
) {
  for (let attempt = 1; attempt <= MAX_ATTEMPTS; attempt += 1) {
    try {
      return await completeUpload(uploadId);
    } catch (error) {
      if (attempt === MAX_ATTEMPTS || !isRetryable(error)) {
        throw wrapError(error, uploadId);
      }
      await retryDelay(100 * 2 ** (attempt - 1));
    }
  }
  throw new UploadError("Could not complete upload", 0, "upload_failed", uploadId);
}

function isRetryable(error: unknown) {
  return (
    error instanceof ApiError &&
    (error.status === 0 || error.status === 408 || error.status === 429 || error.status >= 500)
  );
}

function wrapError(error: unknown, uploadId: string): UploadError {
  if (error instanceof UploadError) return error;
  if (error instanceof ApiError)
    return new UploadError(error.message, error.status, error.code, uploadId);
  return new UploadError("Upload failed", 0, "upload_failed", uploadId);
}

function defaultDelay(milliseconds: number) {
  return new Promise<void>((resolve) => {
    setTimeout(resolve, milliseconds);
  });
}
