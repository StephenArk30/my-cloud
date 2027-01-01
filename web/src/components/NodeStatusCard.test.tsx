import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { NodeStatus } from "../api/client";
import NodeStatusCard from "./NodeStatusCard";

const status: NodeStatus = {
  clusterId: "cluster-1",
  epoch: 3,
  role: "replica",
  appliedSeq: 5,
  primarySeq: 9,
  lagSeq: 4,
  lastSyncAt: null,
  lastError: "connection refused",
};

describe("NodeStatusCard", () => {
  it("renders loading state", () => {
    render(<NodeStatusCard status={null} loading onPromote={vi.fn()} />);
    expect(screen.getByText("节点状态")).toBeInTheDocument();
  });

  it("shows replica lag and requests promotion", () => {
    const onPromote = vi.fn();
    render(<NodeStatusCard status={status} loading={false} onPromote={onPromote} />);
    expect(screen.getByText("副本")).toBeInTheDocument();
    expect(screen.getByText("尚未同步")).toBeInTheDocument();
    expect(screen.getByText("connection refused")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "提升为主节点" }));
    expect(onPromote).toHaveBeenCalledOnce();
  });

  it("shows a healthy primary", () => {
    render(
      <NodeStatusCard
        status={{
          ...status,
          role: "primary",
          primarySeq: 5,
          lagSeq: 0,
          lastSyncAt: "2026-01-01T00:00:00Z",
          lastError: null,
        }}
        loading={false}
        onPromote={vi.fn()}
      />,
    );
    expect(screen.getByText("主节点")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "提升为主节点" })).not.toBeInTheDocument();
  });
});
