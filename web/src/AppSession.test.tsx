import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { login, logout, setToken, setUnauthorizedHandler } from "./api/client";
import App from "./App";

vi.mock("./api/client", async () => {
  const actual = await vi.importActual<typeof import("./api/client")>("./api/client");
  return {
    ...actual,
    login: vi.fn(),
    logout: vi.fn(),
    setToken: vi.fn(),
    setUnauthorizedHandler: vi.fn(),
    getNodeStatus: vi.fn(),
    listFiles: vi.fn(),
    uploadFile: vi.fn(),
    deleteFile: vi.fn(),
    downloadFile: vi.fn(),
  };
});

let unauthorized: (() => void) | undefined;

describe("App sessions", () => {
  beforeEach(() => {
    unauthorized = undefined;
    vi.mocked(login).mockResolvedValue({
      token: "token",
      user: { id: "user-1", username: "admin" },
    });
    vi.mocked(logout).mockResolvedValue(undefined);
    vi.mocked(setUnauthorizedHandler).mockImplementation((handler) => {
      unauthorized = handler;
    });
  });

  async function signIn() {
    fireEvent.change(screen.getByLabelText("用户名"), { target: { value: "admin" } });
    fireEvent.change(screen.getByLabelText("密码"), { target: { value: "secret" } });
    fireEvent.click(screen.getByRole("button", { name: /登\s*录/ }));
    expect(await screen.findByText("节点状态")).toBeInTheDocument();
  }

  it("logs out and clears the in-memory session", async () => {
    render(<App />);
    await signIn();
    fireEvent.click(screen.getByRole("button", { name: /退\s*出/ }));
    expect(await screen.findByRole("heading", { name: "登录网盘" })).toBeInTheDocument();
    expect(logout).toHaveBeenCalledOnce();
    expect(setToken).toHaveBeenCalledWith(null);
  });

  it("returns to login when a request reports an expired session", async () => {
    render(<App />);
    await signIn();
    act(() => {
      unauthorized?.();
    });
    expect(await screen.findByRole("heading", { name: "登录网盘" })).toBeInTheDocument();
  });
});
