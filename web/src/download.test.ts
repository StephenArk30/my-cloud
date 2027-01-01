import { beforeEach, describe, expect, it, vi } from "vitest";
import { issueDownloadTicket, type FileEntry } from "./api/client";
import { downloadFile, navigation } from "./download";

vi.mock("./api/client", async () => {
  const actual = await vi.importActual<typeof import("./api/client")>("./api/client");
  return { ...actual, issueDownloadTicket: vi.fn() };
});

const file: FileEntry = {
  id: "file-1",
  name: "file.txt",
  sizeBytes: 5,
  sha256: "a".repeat(64),
  mimeType: "text/plain",
  createdAt: "2027-01-01T00:00:00Z",
};

describe("native download", () => {
  beforeEach(() => {
    vi.mocked(issueDownloadTicket).mockResolvedValue({
      ticketId: "ticket-1",
      downloadUrl: "/api/v1/files/file-1/content?ticket=secret",
      expiresAt: "2027-01-01T00:05:00Z",
    });
  });

  it("issues a ticket and navigates without a Blob", async () => {
    const navigate = vi.fn();
    await downloadFile(file, navigate);
    expect(issueDownloadTicket).toHaveBeenCalledWith("file-1");
    expect(navigate).toHaveBeenCalledWith("/api/v1/files/file-1/content?ticket=secret");
  });

  it("uses the browser native location by default", async () => {
    const assign = vi.spyOn(navigation, "assign").mockImplementation(() => {});
    await downloadFile(file);
    expect(assign).toHaveBeenCalledWith("/api/v1/files/file-1/content?ticket=secret");
    assign.mockRestore();
  });

  it("does not navigate when ticket issuance fails", async () => {
    vi.mocked(issueDownloadTicket).mockRejectedValue(new Error("unauthorized"));
    const navigate = vi.fn();
    await expect(downloadFile(file, navigate)).rejects.toThrow("unauthorized");
    expect(navigate).not.toHaveBeenCalled();
  });
});
