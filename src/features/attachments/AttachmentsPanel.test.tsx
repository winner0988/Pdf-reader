import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";

import type { AttachmentInfo, DocumentId, Edit, ErrorCode } from "@/ipc/generated/contract";
import { AttachmentsPanel } from "./AttachmentsPanel";
import { formatFileSize } from "./size";
import type { AttachmentsApi } from "./api";

const mockAttachments: AttachmentInfo[] = [
  {
    id: 1,
    name: "document.pdf",
    size: 2048,
    description: "Sample PDF document",
    source: { type: "document" },
    isDangerous: false,
    annotations: 0,
    staysInFile: false,
    extension: ".pdf",
  },
  {
    id: 2,
    name: "payload.exe",
    size: 1048576,
    description: null,
    source: { type: "page", page: 0 },
    isDangerous: true,
    annotations: 0,
    staysInFile: false,
    extension: ".exe",
  },
  {
    id: 3,
    name: "README",
    size: null,
    description: "No extension file",
    source: { type: "document" },
    isDangerous: true,
    annotations: 0,
    staysInFile: false,
    extension: "",
  },
];

describe("formatFileSize", () => {
  it("formats bytes, KB and MB properly", () => {
    expect(formatFileSize(500)).toBe("500 B");
    expect(formatFileSize(1536)).toBe("1.5 KB");
    expect(formatFileSize(2097152)).toBe("2.0 MB");
  });
});

describe("AttachmentsPanel", () => {
  it("shows loading state initially", () => {
    const api: AttachmentsApi = {
      getAttachments: () => new Promise(() => {}),
      saveAttachment: vi.fn(),
      pickAttachmentFile: vi.fn(),
    };

    render(<AttachmentsPanel doc={1 as DocumentId} api={api} />);
    expect(screen.getByText("正在讀取附件…")).toBeInTheDocument();
  });

  it("shows empty state when no attachments exist", async () => {
    const api: AttachmentsApi = {
      getAttachments: vi.fn().mockResolvedValue([]),
      saveAttachment: vi.fn(),
      pickAttachmentFile: vi.fn(),
    };

    render(<AttachmentsPanel doc={1 as DocumentId} api={api} />);
    await waitFor(() => {
      expect(screen.getByText("這份文件沒有附件")).toBeInTheDocument();
    });
  });

  it("renders attachments list with true extensions and danger warnings", async () => {
    const api: AttachmentsApi = {
      getAttachments: vi.fn().mockResolvedValue(mockAttachments),
      saveAttachment: vi.fn(),
      pickAttachmentFile: vi.fn(),
    };

    render(<AttachmentsPanel doc={1 as DocumentId} api={api} />);

    await waitFor(() => {
      expect(screen.getByText("共 3 個附件")).toBeInTheDocument();
    });

    expect(screen.getByText("document.pdf")).toBeInTheDocument();
    expect(screen.getByText(".pdf")).toBeInTheDocument();
    expect(screen.getByText("payload.exe")).toBeInTheDocument();
    expect(screen.getByText(".exe")).toBeInTheDocument();
    expect(screen.getByText("README")).toBeInTheDocument();
    expect(screen.getByText("無副檔名")).toBeInTheDocument();

    const dangerBadges = screen.getAllByTestId("attachment-dangerous");
    expect(dangerBadges).toHaveLength(2);
  });

  it("shows sensitive document warning banner when isSensitive is true", async () => {
    const api: AttachmentsApi = {
      getAttachments: vi.fn().mockResolvedValue(mockAttachments),
      saveAttachment: vi.fn(),
      pickAttachmentFile: vi.fn(),
    };

    render(<AttachmentsPanel doc={1 as DocumentId} isSensitive={true} api={api} />);

    await waitFor(() => {
      expect(screen.getByTestId("sensitive-warning")).toBeInTheDocument();
    });
    expect(screen.getByText("存下來的檔案不在機敏保護內。")).toBeInTheDocument();
  });

  it("saves safe attachment directly without dangerous confirmation dialog", async () => {
    const saveAttachment = vi.fn().mockResolvedValue({ bytes: 2048, marked: true });
    const api: AttachmentsApi = {
      getAttachments: vi.fn().mockResolvedValue(mockAttachments),
      saveAttachment,
      pickAttachmentFile: vi.fn(),
    };

    render(<AttachmentsPanel doc={1 as DocumentId} api={api} />);

    await waitFor(() => {
      expect(screen.getByText("document.pdf")).toBeInTheDocument();
    });

    const saveButtons = screen.getAllByTestId("save-attachment-button");
    fireEvent.click(saveButtons[0]!);

    await waitFor(() => {
      expect(saveAttachment).toHaveBeenCalledWith(1, 1);
    });
    expect(screen.queryByTestId("danger-confirm-dialog")).not.toBeInTheDocument();
  });

  it("requires confirmation before saving a dangerous attachment", async () => {
    const saveAttachment = vi.fn().mockResolvedValue({ bytes: 1048576, marked: true });
    const api: AttachmentsApi = {
      getAttachments: vi.fn().mockResolvedValue(mockAttachments),
      saveAttachment,
      pickAttachmentFile: vi.fn(),
    };

    render(<AttachmentsPanel doc={1 as DocumentId} api={api} />);

    await waitFor(() => {
      expect(screen.getByText("payload.exe")).toBeInTheDocument();
    });

    const saveButtons = screen.getAllByTestId("save-attachment-button");
    // Click on payload.exe's save button
    fireEvent.click(saveButtons[1]!);

    // Danger confirm dialog must appear
    await waitFor(() => {
      expect(screen.getByTestId("danger-confirm-dialog")).toBeInTheDocument();
    });
    expect(screen.getByText("另存可執行檔案")).toBeInTheDocument();
    expect(
      screen.getByText("這是可以執行的檔案類型（.exe）。它來自 PDF，可能有害。只在你信任寄件者時才開啟它。", {
        exact: false,
      }),
    ).toBeInTheDocument();

    // Confirm save
    fireEvent.click(screen.getByTestId("danger-confirm-button"));

    await waitFor(() => {
      expect(saveAttachment).toHaveBeenCalledWith(1, 2);
    });
  });

  it("says so when the saved file could not be marked as from the internet", async () => {
    const saveAttachment = vi.fn().mockResolvedValue({ bytes: 2048, marked: false });
    const api: AttachmentsApi = {
      getAttachments: vi.fn().mockResolvedValue(mockAttachments),
      saveAttachment,
      pickAttachmentFile: vi.fn(),
    };

    render(<AttachmentsPanel doc={1 as DocumentId} api={api} />);

    await waitFor(() => {
      expect(screen.getByText("document.pdf")).toBeInTheDocument();
    });

    const saveButtons = screen.getAllByTestId("save-attachment-button");
    fireEvent.click(saveButtons[0]!);

    await waitFor(() => {
      expect(
        screen.getByText("這個檔案沒有『來自網際網路』的標記，Windows 不會在開啟前額外檢查。"),
      ).toBeInTheDocument();
    });
  });
});

describe("attaching and deleting (B14-01)", () => {
  const named = (id: number, name: string, page?: number): AttachmentInfo => ({
    id,
    name,
    size: 10,
    description: null,
    source: page === undefined ? { type: "document" } : { type: "page", page },
    isDangerous: false,
    extension: ".txt",
    annotations: page === undefined ? 0 : 1,
    staysInFile: false,
  });

  /** A document whose attachments change as the app's do: each edit gives it a new id. */
  function setup(
    first: AttachmentInfo[],
    options: { allowed?: boolean; fail?: ErrorCode; picked?: string | null } = {},
  ) {
    const lists = new Map<DocumentId, AttachmentInfo[]>([[1, first]]);
    const edits: Edit[] = [];
    const api: AttachmentsApi = {
      getAttachments: vi.fn((doc: DocumentId) => Promise.resolve(lists.get(doc)!)),
      saveAttachment: vi.fn(),
      pickAttachmentFile: vi.fn(() =>
        Promise.resolve(options.picked === null ? null : { file: 4, name: options.picked ?? "new.txt" }),
      ),
    };
    const control: { undo?: () => void } = {};
    function App() {
      const [doc, setDoc] = useState<DocumentId>(1);
      control.undo = () => {
        lists.set(doc + 1, lists.get(doc - 1)!);
        setDoc(doc + 1);
      };
      const apply = (edit: Edit) => {
        edits.push(edit);
        if (options.fail) return Promise.reject({ code: options.fail, message: "" });
        const now = lists.get(doc)!;
        lists.set(
          doc + 1,
          edit.kind === "deleteAttachment"
            ? now.filter((item) => item.id !== edit.attachment)
            : [...now, named(90, "new.txt")],
        );
        setDoc(doc + 1);
        return Promise.resolve();
      };
      return (
        <AttachmentsPanel
          doc={doc}
          api={api}
          editing={{ allowed: options.allowed ?? true, apply }}
        />
      );
    }
    render(<App />);
    return { api, edits, control };
  }

  const addButton = () => screen.findByRole("button", { name: "新增附件…" });
  const deleteButton = (name: string) => screen.findByRole("button", { name: `刪除附件「${name}」…` });
  const confirmDelete = async (name: string) => {
    await userEvent.click(await deleteButton(name));
    await userEvent.click(screen.getByRole("button", { name: "刪除" }));
  };

  it("attaches the chosen file to a document without attachments, and says so", async () => {
    const { api, edits } = setup([]);
    await screen.findByText("這份文件沒有附件");
    await userEvent.click(await addButton());
    expect(await screen.findByText("new.txt")).toBeInTheDocument();
    expect(api.pickAttachmentFile).toHaveBeenCalledWith(1);
    expect(edits).toEqual([{ kind: "addAttachment", file: 4 }]);
    expect(screen.getByRole("status")).toHaveTextContent("已附加「new.txt」");
    expect(await addButton()).toHaveFocus();
    expect(screen.queryByText("這份文件沒有附件")).toBeNull();
  });

  it("does nothing when no file is chosen", async () => {
    const { edits } = setup([named(1, "a.txt")], { picked: null });
    await userEvent.click(await addButton());
    await waitFor(async () => expect(await addButton()).toHaveAttribute("aria-disabled", "false"));
    expect(edits).toEqual([]);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("asks before deleting, and changes nothing when the answer is no", async () => {
    const { edits } = setup([named(1, "a.txt", 2)]);
    await userEvent.click(await deleteButton("a.txt"));
    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveTextContent("要從這份文件刪除「a.txt」嗎？");
    expect(dialog).toHaveTextContent("它在頁面上的 1 個圖示，以及對圖示的回覆，也會移除。");
    expect(dialog).not.toHaveTextContent("簽章");
    await userEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(edits).toEqual([]);
  });

  it("tells that the content stays in a file that is only added to", async () => {
    setup([{ ...named(1, "a.txt"), staysInFile: true }]);
    await userEvent.click(await deleteButton("a.txt"));
    expect(screen.getByRole("dialog")).toHaveTextContent("它的內容仍留在檔案裡");
    expect(screen.getByRole("dialog")).not.toHaveTextContent("圖示");
  });

  it("tells of the icons of an attachment that is the document's and on pages", async () => {
    setup([{ ...named(1, "a.txt"), annotations: 3 }]);
    await userEvent.click(await deleteButton("a.txt"));
    expect(screen.getByRole("dialog")).toHaveTextContent("它在頁面上的 3 個圖示");
  });

  it("leaves the focus alone when the user has gone on to something else", async () => {
    const { api } = setup([named(1, "a.txt"), named(2, "b.txt")]);
    render(<input aria-label="search" />);
    await deleteButton("a.txt");
    let show: (items: AttachmentInfo[]) => void = () => {};
    vi.mocked(api.getAttachments).mockReturnValue(new Promise((resolve) => (show = resolve)));
    await confirmDelete("a.txt");
    const search = screen.getByRole("textbox", { name: "search" });
    await userEvent.type(search, "hel");
    await act(async () => show([named(2, "b.txt")]));
    await waitFor(() => expect(screen.queryByText("a.txt")).toBeNull());
    await userEvent.keyboard("lo");
    expect(search).toHaveValue("hello");
  });

  it("gives the focus to the next attachment, then the last, then the add button", async () => {
    const { edits } = setup([named(1, "a.txt"), named(2, "b.txt"), named(3, "c.txt")]);
    await confirmDelete("b.txt");
    await waitFor(() => expect(screen.queryByText("b.txt")).toBeNull());
    expect(edits).toEqual([{ kind: "deleteAttachment", attachment: 2 }]);
    expect(screen.getByRole("status")).toHaveTextContent("已刪除附件「b.txt」");
    expect(await deleteButton("c.txt")).toHaveFocus();
    await confirmDelete("c.txt");
    await waitFor(() => expect(screen.queryByText("c.txt")).toBeNull());
    expect(await deleteButton("a.txt")).toHaveFocus();
    await confirmDelete("a.txt");
    await screen.findByText("這份文件沒有附件");
    expect(await addButton()).toHaveFocus();
    expect(screen.getByRole("status")).toHaveTextContent("已刪除附件「a.txt」");
  });

  it("no longer says what was done once it is undone", async () => {
    const { control } = setup([named(1, "a.txt")]);
    await confirmDelete("a.txt");
    await screen.findByText("這份文件沒有附件");
    expect(screen.getByRole("status")).toBeInTheDocument();
    act(() => control.undo!());
    expect(await screen.findByText("a.txt")).toBeInTheDocument();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it.each<[ErrorCode, string]>([
    ["tooLarge", "這個檔案超過 64 MB，沒有附加。"],
    ["limitExceeded", "請先儲存文件再試一次"],
    ["corrupted", "附件清單已損壞，或這個檔案在文件裡另有用途"],
    ["unreadable", "無法讀取這個檔案"],
    ["notAllowed", "作者不允許"],
    ["damaged", "這個 PDF 檔案的內部已損壞"],
    ["workerCrashed", "文件沒有改變。請再試一次。"],
  ])("says why an edit was refused: %s", async (fail, text) => {
    setup([named(1, "a.txt")], { fail });
    await userEvent.click(await addButton());
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(text));
    await confirmDelete("a.txt");
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(text));
    expect(screen.getByText("a.txt")).toBeInTheDocument();
    expect(await deleteButton("a.txt")).toHaveFocus();
  });

  it("offers neither when the author does not allow changes, nor without an editor", async () => {
    setup([named(1, "a.txt")], { allowed: false });
    await screen.findByText("a.txt");
    expect(screen.queryByRole("button", { name: "新增附件…" })).toBeNull();
    expect(screen.queryByRole("button", { name: /刪除附件/ })).toBeNull();
  });

  it("does one thing at a time", async () => {
    let choose: (file: null) => void = () => {};
    const { api } = setup([named(1, "a.txt")]);
    vi.mocked(api.pickAttachmentFile).mockReturnValue(new Promise((resolve) => (choose = resolve)));
    await userEvent.click(await addButton());
    await userEvent.click(await addButton());
    expect(api.pickAttachmentFile).toHaveBeenCalledTimes(1);
    await userEvent.click(await deleteButton("a.txt"));
    expect(screen.queryByRole("dialog")).toBeNull();
    await act(async () => choose(null));
    await userEvent.click(await deleteButton("a.txt"));
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });
});
