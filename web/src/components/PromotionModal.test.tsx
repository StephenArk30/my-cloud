import { App as AntdApp } from "antd";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { promoteNode, type NodeStatus } from "../api/client";
import PromotionModal from "./PromotionModal";

vi.mock("../api/client", () => ({ promoteNode: vi.fn() }));

const status: NodeStatus = {
  clusterId: "cluster-1",
  epoch: 2,
  role: "replica",
  appliedSeq: 8,
  primarySeq: 8,
  lagSeq: 0,
  lastSyncAt: null,
  lastError: null,
};

describe("PromotionModal", () => {
  it("requires the separate promotion token", async () => {
    render(
      <AntdApp>
        <PromotionModal open status={status} onCancel={vi.fn()} onSuccess={vi.fn()} />
      </AntdApp>,
    );
    fireEvent.click(screen.getByRole("button", { name: "提升为主节点" }));
    expect(await screen.findByText("请输入提升令牌")).toBeInTheDocument();
    expect(promoteNode).not.toHaveBeenCalled();
  });

  it("promotes with explicit confirmation", async () => {
    const updated = { ...status, role: "primary" as const, epoch: 3 };
    vi.mocked(promoteNode).mockResolvedValue(updated);
    const onSuccess = vi.fn();
    render(
      <AntdApp>
        <PromotionModal open status={status} onCancel={vi.fn()} onSuccess={onSuccess} />
      </AntdApp>,
    );
    fireEvent.change(screen.getByLabelText("提升令牌"), { target: { value: "secret" } });
    fireEvent.click(screen.getByRole("button", { name: "提升为主节点" }));
    await waitFor(() => {
      expect(onSuccess).toHaveBeenCalledWith(updated);
    });
    expect(promoteNode).toHaveBeenCalledWith(status, "secret");
  });

  it("surfaces rejected promotions", async () => {
    vi.mocked(promoteNode).mockRejectedValue(new Error("old primary is active"));
    render(
      <AntdApp>
        <PromotionModal open status={status} onCancel={vi.fn()} onSuccess={vi.fn()} />
      </AntdApp>,
    );
    fireEvent.change(screen.getByLabelText("提升令牌"), { target: { value: "secret" } });
    fireEvent.click(screen.getByRole("button", { name: "提升为主节点" }));
    expect(await screen.findByText("old primary is active")).toBeInTheDocument();
  });
});
