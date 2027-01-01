import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import App from "./App";

describe("App", () => {
  it("shows the login journey and switches languages", () => {
    render(<App />);
    expect(screen.getByRole("heading", { name: "登录网盘" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /登\s*录/ })).toBeInTheDocument();

    fireEvent.mouseDown(screen.getByRole("combobox", { name: "语言" }));
    fireEvent.click(screen.getByText("English"));
    expect(screen.getByRole("heading", { name: "Sign in to My Cloud" })).toBeInTheDocument();
  });
});
