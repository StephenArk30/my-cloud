import { App as AntdApp, ConfigProvider } from "antd";
import zhCN from "antd/locale/zh_CN";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  deleteFile,
  getNodeStatus,
  listFiles,
  type FileEntry,
  type NodeStatus,
} from "../api/client";
import { downloadFile } from "../download";
import { uploadFile } from "../uploader";
import Dashboard from "./Dashboard";

vi.mock("../api/client", () => ({
  deleteFile: vi.fn(),
  getNodeStatus: vi.fn(),
  listFiles: vi.fn(),
}));
vi.mock("../download", () => ({ downloadFile: vi.fn() }));
vi.mock("../uploader", () => ({
  uploadFile: vi.fn(),
  UploadError: class UploadError extends Error {
    constructor(
      _message: string,
      _status: number,
      _code: string,
      public uploadId?: string,
    ) {
      super(_message);
      this.name = "UploadError";
    }
  },
}));

const file: FileEntry = {
  id: "file-1",
  name: "report.pdf",
  sizeBytes: 512,
  sha256: "a".repeat(64),
  mimeType: "application/pdf",
  createdAt: "2026-01-01T00:00:00Z",
};
const largeFile = { ...file, id: "file-2", name: "video.mp4", sizeBytes: 2048 };
const primary: NodeStatus = {
  clusterId: "cluster-1",
  epoch: 1,
  role: "primary",
  appliedSeq: 2,
  primarySeq: 2,
  lagSeq: 0,
  lastSyncAt: null,
  lastError: null,
};

function renderDashboard() {
  return render(
    <ConfigProvider locale={zhCN}>
      <AntdApp>
        <Dashboard />
      </AntdApp>
    </ConfigProvider>,
  );
}

describe("Dashboard", () => {
  beforeEach(() => {
    vi.mocked(getNodeStatus).mockResolvedValue(primary);
    vi.mocked(listFiles).mockResolvedValue({ files: [file, largeFile], nextCursor: null });
    vi.mocked(deleteFile).mockResolvedValue(undefined);
    vi.mocked(downloadFile).mockResolvedValue(undefined);
    vi.mocked(uploadFile).mockResolvedValue(file);
  });

  it("loads files and primary status", async () => {
    renderDashboard();
    expect(await screen.findByText("report.pdf")).toBeInTheDocument();
    expect(screen.getByText("video.mp4")).toBeInTheDocument();
    expect(screen.getByText("512 B")).toBeInTheDocument();
    expect(screen.getByText("2.00 KiB")).toBeInTheDocument();
    expect(screen.queryByText("副本为只读模式")).not.toBeInTheDocument();
    expect(getNodeStatus).toHaveBeenCalled();
  });

  it("paginates additional files", async () => {
    vi.mocked(listFiles)
      .mockResolvedValueOnce({ files: [file], nextCursor: "cursor" })
      .mockResolvedValueOnce({ files: [largeFile], nextCursor: null });
    renderDashboard();
    fireEvent.click(await screen.findByRole("button", { name: "加载更多" }));
    expect(await screen.findByText("video.mp4")).toBeInTheDocument();
    expect(listFiles).toHaveBeenCalledWith("cursor");
  });

  it("disables writes on a replica", async () => {
    vi.mocked(getNodeStatus).mockResolvedValue({ ...primary, role: "replica" });
    renderDashboard();
    expect(await screen.findByText("副本为只读模式")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /上传文件/ })).toBeDisabled();
    for (const button of screen.getAllByRole("button", { name: /删\s*除/ })) {
      expect(button).toBeDisabled();
    }
  });

  it("uploads and refreshes the list", async () => {
    vi.mocked(uploadFile).mockImplementation((_file, onProgress) => {
      onProgress(50);
      return Promise.resolve(file);
    });
    const { container } = renderDashboard();
    await screen.findByText("report.pdf");
    const input = container.querySelector('input[type="file"]');
    if (!input) throw new Error("missing upload input");
    fireEvent.change(input, { target: { files: [new File(["hello"], "hello.txt")] } });
    await waitFor(() => {
      expect(uploadFile).toHaveBeenCalled();
    });
    expect(await screen.findByText("上传成功")).toBeInTheDocument();
    await waitFor(() => {
      expect(vi.mocked(listFiles).mock.calls.length).toBeGreaterThan(1);
    });
  });

  it("deletes a file after confirmation", async () => {
    renderDashboard();
    await screen.findByText("report.pdf");
    const deleteButton = screen.getAllByRole("button", { name: /删\s*除/ })[0];
    if (!deleteButton) throw new Error("missing delete button");
    fireEvent.click(deleteButton);
    fireEvent.click(screen.getByRole("button", { name: /确/ }));
    await waitFor(
      () => {
        expect(deleteFile).toHaveBeenCalledWith("file-1");
      },
      { timeout: 5000 },
    );
  }, 15_000);

  it("uses the native download ticket flow", async () => {
    renderDashboard();
    await screen.findByText("report.pdf");
    const downloadButton = screen.getAllByRole("button", { name: /下\s*载/ })[0];
    if (!downloadButton) throw new Error("missing download button");
    fireEvent.click(downloadButton);
    await waitFor(() => {
      expect(downloadFile).toHaveBeenCalledWith(file);
    });
  });

  it("reports upload failures", async () => {
    vi.mocked(uploadFile).mockRejectedValue(new Error("upload unavailable"));
    const { container } = renderDashboard();
    await screen.findByText("report.pdf");
    const input = container.querySelector('input[type="file"]');
    if (!input) throw new Error("missing upload input");
    fireEvent.change(input, { target: { files: [new File(["hello"], "hello.txt")] } });
    expect(await screen.findByText("upload unavailable")).toBeInTheDocument();
  });

  it("retries a failed upload with its saved session", async () => {
    const { UploadError } = await import("../uploader");
    vi.mocked(uploadFile)
      .mockRejectedValueOnce(new UploadError("failed", 500, "server_error", "upload-1"))
      .mockResolvedValue(file);
    const { container } = renderDashboard();
    await screen.findByText("report.pdf");
    const input = container.querySelector('input[type="file"]');
    if (!input) throw new Error("missing upload input");
    fireEvent.change(input, { target: { files: [new File(["hello"], "hello.txt")] } });
    expect(await screen.findByText("上传失败")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /重\s*试/ }));
    await waitFor(() => {
      expect(uploadFile).toHaveBeenCalledTimes(2);
    });
    expect(vi.mocked(uploadFile).mock.calls[1]?.[3]).toEqual({ resume: { uploadId: "upload-1" } });
  });

  it("reports deletion failures", async () => {
    vi.mocked(deleteFile).mockRejectedValue(new Error("delete unavailable"));
    renderDashboard();
    await screen.findByText("report.pdf");
    const button = screen.getAllByRole("button", { name: /删\s*除/ })[0];
    if (!button) throw new Error("missing delete button");
    fireEvent.click(button);
    fireEvent.click(screen.getByRole("button", { name: /确/ }));
    expect(await screen.findByText("delete unavailable")).toBeInTheDocument();
  }, 15_000);

  it("reports download failures", async () => {
    vi.mocked(downloadFile).mockRejectedValue(new Error("download unavailable"));
    renderDashboard();
    await screen.findByText("report.pdf");
    const button = screen.getAllByRole("button", { name: /下\s*载/ })[0];
    if (!button) throw new Error("missing download button");
    fireEvent.click(button);
    expect(await screen.findByText("download unavailable")).toBeInTheDocument();
  });

  it("shows loading errors", async () => {
    vi.mocked(listFiles).mockRejectedValue(new Error("list unavailable"));
    vi.mocked(getNodeStatus).mockRejectedValue(new Error("status unavailable"));
    renderDashboard();
    expect(await screen.findByText("list unavailable")).toBeInTheDocument();
    expect(await screen.findByText("status unavailable")).toBeInTheDocument();
  });
});
