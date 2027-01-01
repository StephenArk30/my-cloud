import { issueDownloadTicket, type FileEntry } from "./api/client";

export type Navigate = (url: string) => void;

export const navigation = {
  assign: (url: string) => {
    window.location.assign(url);
  },
};

export async function downloadFile(file: FileEntry, navigate: Navigate = navigation.assign) {
  const ticket = await issueDownloadTicket(file.id);
  navigate(ticket.downloadUrl);
}
