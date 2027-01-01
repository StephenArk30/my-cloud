import { App as AntdApp } from "antd";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { login, type User } from "../api/client";
import LoginPage from "./LoginPage";

vi.mock("../api/client", () => ({ login: vi.fn() }));

const user: User = { id: "user-1", username: "admin" };

describe("LoginPage", () => {
  beforeEach(() => {
    vi.mocked(login).mockReset();
  });

  it("validates required credentials", async () => {
    render(
      <AntdApp>
        <LoginPage onSuccess={vi.fn()} />
      </AntdApp>,
    );
    fireEvent.click(screen.getByRole("button", { name: /登\s*录/ }));
    expect(await screen.findByText("请输入用户名")).toBeInTheDocument();
    expect(await screen.findByText("请输入密码")).toBeInTheDocument();
    expect(login).not.toHaveBeenCalled();
  });

  it("submits credentials and returns the user", async () => {
    vi.mocked(login).mockResolvedValue({ token: "token", user });
    const onSuccess = vi.fn();
    render(
      <AntdApp>
        <LoginPage onSuccess={onSuccess} />
      </AntdApp>,
    );
    fireEvent.change(screen.getByLabelText("用户名"), { target: { value: "admin" } });
    fireEvent.change(screen.getByLabelText("密码"), { target: { value: "secret" } });
    fireEvent.click(screen.getByRole("button", { name: /登\s*录/ }));
    await waitFor(() => {
      expect(onSuccess).toHaveBeenCalledWith(user);
    });
    expect(login).toHaveBeenCalledWith("admin", "secret");
  });

  it("uses a localized fallback for unexpected failures", async () => {
    vi.mocked(login).mockRejectedValue("unknown failure");
    render(
      <AntdApp>
        <LoginPage onSuccess={vi.fn()} />
      </AntdApp>,
    );
    fireEvent.change(screen.getByLabelText("用户名"), { target: { value: "admin" } });
    fireEvent.change(screen.getByLabelText("密码"), { target: { value: "wrong" } });
    fireEvent.click(screen.getByRole("button", { name: /登\s*录/ }));
    expect(await screen.findByText("登录失败")).toBeInTheDocument();
  });

  it("shows authentication errors", async () => {
    vi.mocked(login).mockRejectedValue(new Error("invalid credentials"));
    render(
      <AntdApp>
        <LoginPage onSuccess={vi.fn()} />
      </AntdApp>,
    );
    fireEvent.change(screen.getByLabelText("用户名"), { target: { value: "admin" } });
    fireEvent.change(screen.getByLabelText("密码"), { target: { value: "wrong" } });
    fireEvent.click(screen.getByRole("button", { name: /登\s*录/ }));
    expect(await screen.findByText("invalid credentials")).toBeInTheDocument();
  });
});
