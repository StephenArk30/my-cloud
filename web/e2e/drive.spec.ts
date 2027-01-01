import { expect, test, type APIRequestContext } from "@playwright/test";
import { readFile } from "node:fs/promises";

const password = process.env.E2E_ADMIN_PASSWORD ?? "replace-with-a-long-random-admin-password";
const replicaUrl = process.env.REPLICA_URL ?? "http://127.0.0.1:8081";
const CHUNK_SIZE = 8 * 1024 * 1024;

async function apiLogin(request: APIRequestContext, baseUrl: string) {
  const response = await request.post(`${baseUrl}/api/v1/auth/login`, {
    data: { username: "admin", password },
  });
  expect(response.ok()).toBe(true);
  const body: unknown = await response.json();
  if (typeof body !== "object" || body === null || !("token" in body)) {
    throw new Error("login response did not contain a token");
  }
  const token = body.token;
  if (typeof token !== "string") throw new Error("login token was not a string");
  return token;
}

async function files(request: APIRequestContext, baseUrl: string, token: string) {
  const response = await request.get(`${baseUrl}/api/v1/files?limit=100`, {
    headers: { Authorization: `Bearer ${token}` },
  });
  expect(response.ok()).toBe(true);
  const body: unknown = await response.json();
  if (
    typeof body !== "object" ||
    body === null ||
    !("files" in body) ||
    !Array.isArray(body.files)
  ) {
    throw new Error("invalid file list");
  }
  return body.files as Array<{ id: string; name: string }>;
}

test("chunked upload retries, replicates, and supports native range downloads", async ({
  page,
  request,
}) => {
  const primaryUrl = process.env.PRIMARY_URL ?? "http://127.0.0.1:8080";
  const filename = `e2e-${Date.now().toString()}.bin`;
  const content = Buffer.alloc(CHUNK_SIZE + 1, 42);

  await page.goto("/");
  await page.getByLabel("用户名").fill("admin");
  await page.getByLabel("密码").fill(password);
  await page.getByRole("button", { name: /登\s*录/ }).click();
  await expect(page.getByText("节点状态")).toBeVisible();

  let failedFirstChunk = false;
  await page.route("**/api/v1/uploads/*/chunks", async (route) => {
    const offset = route.request().headers()["x-chunk-offset"];
    if (offset === "0" && !failedFirstChunk) {
      failedFirstChunk = true;
      await route.fulfill({ status: 500 });
    } else {
      await route.continue();
    }
  });
  await page
    .locator('input[type="file"]')
    .setInputFiles({ name: filename, mimeType: "application/octet-stream", buffer: content });
  await expect(page.getByText(filename)).toBeVisible({ timeout: 30_000 });
  expect(failedFirstChunk).toBe(true);

  const primaryToken = await apiLogin(request, primaryUrl);
  const replicaToken = await apiLogin(request, replicaUrl);
  let fileId = "";
  await expect
    .poll(async () => {
      const replicated = await files(request, replicaUrl, replicaToken);
      const match = replicated.find((file) => file.name === filename);
      fileId = match?.id ?? "";
      return match?.name;
    })
    .toBe(filename);

  const replicaDownload = await request.get(`${replicaUrl}/api/v1/files/${fileId}/content`, {
    headers: { Authorization: `Bearer ${replicaToken}`, Range: "bytes=0-4" },
  });
  expect(replicaDownload.status()).toBe(206);
  expect((await replicaDownload.body()).equals(content.subarray(0, 5))).toBe(true);

  const ticketResponse = await request.post(
    `${primaryUrl}/api/v1/files/${fileId}/download-ticket`,
    {
      headers: { Authorization: `Bearer ${primaryToken}` },
    },
  );
  expect(ticketResponse.ok()).toBe(true);
  const ticket: unknown = await ticketResponse.json();
  if (typeof ticket !== "object" || ticket === null || !("downloadUrl" in ticket)) {
    throw new Error("ticket response did not contain a URL");
  }
  const downloadUrl = ticket.downloadUrl;
  if (typeof downloadUrl !== "string") throw new Error("ticket URL was not a string");

  const firstRange = await request.get(`${primaryUrl}${downloadUrl}`, {
    headers: { Range: "bytes=0-4" },
  });
  expect(firstRange.status()).toBe(206);
  expect((await firstRange.body()).equals(content.subarray(0, 5))).toBe(true);
  const secondRange = await request.get(`${primaryUrl}${downloadUrl}`, {
    headers: { Range: "bytes=5-" },
  });
  expect(secondRange.status()).toBe(206);
  expect((await secondRange.body()).equals(content.subarray(5))).toBe(true);

  const downloadEvent = page.waitForEvent("download");
  await page
    .getByRole("row", { name: new RegExp(filename) })
    .getByRole("button", { name: /下\s*载/ })
    .click();
  const nativeDownload = await downloadEvent;
  const downloadedPath = await nativeDownload.path();
  if (!downloadedPath) throw new Error("browser did not provide a download path");
  expect((await readFile(downloadedPath)).equals(content)).toBe(true);

  await page
    .getByRole("row", { name: new RegExp(filename) })
    .getByRole("button", { name: /删\s*除/ })
    .click();
  await page.getByRole("button", { name: /确\s*定/ }).click();
  await expect
    .poll(async () =>
      (await files(request, replicaUrl, replicaToken)).some((file) => file.id === fileId),
    )
    .toBe(false);
});
