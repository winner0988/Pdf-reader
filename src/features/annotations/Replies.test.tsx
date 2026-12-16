import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { AnnotationsListPanel } from "@/features/annotations/AnnotationsListPanel";
import type { AnnotationsListApi } from "@/features/annotations/listApi";
import { annotationLabel, authorNameProblem } from "@/features/annotations/model";
import { NoteDialog } from "@/features/annotations/NoteDialog";
import { createAnnotationSource } from "@/features/annotations/source";
import { SettingsDialog } from "@/features/settings/SettingsDialog";
import { SettingsProvider } from "@/features/settings/SettingsProvider";
import { DEFAULT_SETTINGS, type Settings, type SettingsApi } from "@/features/settings/api";
import { ReaderShell } from "@/features/shell/ReaderShell";
import { demoDocument } from "@/features/shell/demo";
import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import { strings } from "@/i18n";
import {
  LIMITS,
  type AnnotationId,
  type AnnotationReply,
  type AnnotationSummaryItem,
  type DocumentId,
  type Edit,
  type PageAnnotation,
} from "@/ipc/generated/contract";
import { expectAccessible } from "@/test/axe";

const t = strings.annotations;
const rt = strings.annotations.replies;
const st = strings.settings;

const sampleDate = {
  year: 2026,
  month: 11,
  day: 24,
  hour: 11,
  minute: 0,
  second: 0,
  tzOffsetMinutes: 480,
};

const replyEditable: AnnotationReply = {
  id: 101 as AnnotationId,
  text: "Editable reply <img src=x onerror=alert(1)>",
  author: "Alice",
  date: sampleDate,
  editable: true,
};

const replyOtherAuthor: AnnotationReply = {
  id: 102 as AnnotationId,
  text: "Another reviewer's reply",
  author: "Bob",
  date: null,
  editable: false,
};

const noteWithReplies: PageAnnotation = {
  id: 50 as AnnotationId,
  kind: "note",
  rect: { x0: 120, y0: 140, x1: 140, y1: 160 },
  color: null,
  text: "Parent discussion note",
  picture: null,
  lineEnds: null,
  vertices: null,
  shapeCloudy: false,
  shapeColor: null,
  shapeWidth: null,
  author: "Reviewer A",
  date: sampleDate,
  replies: [replyEditable, replyOtherAuthor],
};

const highlightWithReply: PageAnnotation = {
  id: 51 as AnnotationId,
  kind: "highlight",
  rect: { x0: 72, y0: 200, x1: 200, y1: 220 },
  color: "yellow",
  text: null,
  picture: null,
  lineEnds: null,
  vertices: null,
  shapeCloudy: false,
  shapeColor: null,
  shapeWidth: null,
  author: "Reviewer A",
  replies: [replyEditable],
};

describe("authorNameProblem", () => {
  it("validates single-line length and rejects control or invisible formatting characters", () => {
    expect(authorNameProblem("")).toBeNull();
    expect(authorNameProblem("   ")).toBeNull();
    expect(authorNameProblem("王小明")).toBeNull();
    expect(authorNameProblem("a".repeat(LIMITS.maxAuthorNameChars))).toBeNull();
    expect(authorNameProblem("a".repeat(LIMITS.maxAuthorNameChars + 1))).toBe("tooLong");
    expect(authorNameProblem("Alice\nBob")).toBe("invalid");
    expect(authorNameProblem("Alice\tBob")).toBe("invalid");
    expect(authorNameProblem("Alice\u202eBob")).toBe("invalid");
    expect(authorNameProblem("Alice\u200bBob")).toBe("invalid");
  });
});

describe("AnnotationsListPanel replies (B5-08)", () => {
  const summaryItems: AnnotationSummaryItem[] = [
    {
      id: 50 as AnnotationId,
      pageIndex: 0,
      kind: "note",
      rect: noteWithReplies.rect,
      text: "Parent discussion note",
      author: "Reviewer A",
      date: sampleDate,
      replies: [replyEditable, replyOtherAuthor],
    },
    {
      id: 51 as AnnotationId,
      pageIndex: 0,
      kind: "highlight",
      rect: highlightWithReply.rect,
      text: "Highlighted excerpt",
      replies: [],
    },
  ];

  function makeApi(items: AnnotationSummaryItem[] = summaryItems): AnnotationsListApi {
    return {
      getAnnotationSummary: vi.fn().mockResolvedValue({ items, truncated: false }),
    };
  }

  it("shows reply count, expands thread with plain text author/date, supports add/edit/delete, and passes axe", async () => {
    const user = userEvent.setup();
    const onEdit = vi.fn();
    render(
      <AnnotationsListPanel
        doc={1 as DocumentId}
        allowed
        onEdit={onEdit}
        api={makeApi()}
        delayMs={0}
      />,
    );

    const toggles = await screen.findAllByTestId("annotation-replies-toggle");
    expect(toggles[0]).toHaveTextContent(rt.count(2));
    expect(toggles[0]).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByTestId("annotation-replies-thread")).not.toBeInTheDocument();

    // Expand the first annotation's replies.
    await user.click(toggles[0]!);
    expect(toggles[0]).toHaveAttribute("aria-expanded", "true");

    const thread = screen.getByTestId("annotation-replies-thread");
    const replyItems = within(thread).getAllByTestId("annotation-reply-item");
    expect(replyItems).toHaveLength(2);
    // Untrusted HTML-like text is rendered strictly as plain text (no <img> element created).
    expect(replyItems[0]).toHaveTextContent("Alice");
    expect(replyItems[0]).toHaveTextContent("2026-11-24 11:00:00 UTC+08:00");
    expect(replyItems[0]).toHaveTextContent("Editable reply <img src=x onerror=alert(1)>");
    expect(replyItems[0]!.querySelector("img")).toBeNull();
    // Reply 2 has no date -> no date string shown, and editable=false -> no Edit button.
    expect(replyItems[1]).toHaveTextContent("Bob");
    expect(within(replyItems[1]!).queryByRole("button", { name: rt.editReply })).toBeNull();
    expect(within(replyItems[1]!).getByRole("button", { name: rt.deleteReply })).toBeInTheDocument();

    // Axe check with expanded reply thread & form open.
    await expectAccessible(document.body, {
      skip: { region: "panel rendered standalone in unit test" },
    });

    // Inline edit of editable reply sends setNoteText.
    await user.click(within(replyItems[0]!).getByRole("button", { name: rt.editReply }));
    const editBox = within(replyItems[0]!).getByLabelText(rt.editLabel);
    await user.clear(editBox);
    await user.type(editBox, "Updated reply");
    await user.click(within(replyItems[0]!).getByRole("button", { name: rt.saveEdit }));
    expect(onEdit).toHaveBeenLastCalledWith({
      kind: "setNoteText",
      page: 0,
      annotation: 101,
      text: "Updated reply",
    } satisfies Edit);

    // Delete reply sends deleteAnnotation for that reply's id.
    await user.click(within(replyItems[1]!).getByRole("button", { name: rt.deleteReply }));
    expect(onEdit).toHaveBeenLastCalledWith({
      kind: "deleteAnnotation",
      page: 0,
      annotation: 102,
    } satisfies Edit);

    // Add a new reply sends addReply.
    const input = within(thread).getByLabelText(rt.inputLabel);
    await user.type(input, "Brand new reply");
    await user.click(within(thread).getByRole("button", { name: rt.submit }));
    expect(onEdit).toHaveBeenLastCalledWith({
      kind: "addReply",
      page: 0,
      inReplyTo: 50,
      text: "Brand new reply",
    } satisfies Edit);
  });

  it("allows expanding existing replies read-only when author forbids annotating", async () => {
    const user = userEvent.setup();
    render(
      <AnnotationsListPanel
        doc={1 as DocumentId}
        allowed={false}
        onEdit={vi.fn()}
        api={makeApi()}
        delayMs={0}
      />,
    );

    // Only the annotation with existing replies shows a toggle when annotating is forbidden.
    const toggles = await screen.findAllByTestId("annotation-replies-toggle");
    expect(toggles).toHaveLength(1);
    await user.click(toggles[0]!);

    const thread = screen.getByTestId("annotation-replies-thread");
    expect(thread).toHaveTextContent(rt.cannotReply);
    expect(within(thread).queryByLabelText(rt.inputLabel)).toBeNull();
    expect(within(thread).queryByRole("button", { name: rt.editReply })).toBeNull();
    expect(within(thread).queryByRole("button", { name: rt.deleteReply })).toBeNull();
  });
});

describe("NoteDialog reply thread and axe (B5-08)", () => {
  it("displays note replies, submits new replies, and passes axe", async () => {
    const user = userEvent.setup();
    const onSave = vi.fn();
    const onAddReply = vi.fn();
    const onEditReply = vi.fn();
    const onDeleteReply = vi.fn();
    const onCancel = vi.fn();

    render(
      <NoteDialog
        initial={noteWithReplies.text}
        annotation={noteWithReplies}
        mode="edit"
        allowed
        onSave={onSave}
        onAddReply={onAddReply}
        onEditReply={onEditReply}
        onDeleteReply={onDeleteReply}
        onCancel={onCancel}
      />,
    );

    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveTextContent("Reviewer A");
    expect(within(dialog).getAllByTestId("annotation-reply-item")).toHaveLength(2);
    await expectAccessible(document.body);

    // Empty reply shows validation error.
    await user.click(within(dialog).getByRole("button", { name: rt.submit }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent(rt.emptyError);
    expect(onAddReply).not.toHaveBeenCalled();

    // Valid reply calls onAddReply.
    await user.type(within(dialog).getByLabelText(rt.inputLabel), "Dialog reply");
    await user.click(within(dialog).getByRole("button", { name: rt.submit }));
    expect(onAddReply).toHaveBeenCalledWith("Dialog reply");
  });

  it("opens in replies-only mode for non-note annotations and refreshes live when doc changes", async () => {
    const updatedHighlight: PageAnnotation = {
      ...highlightWithReply,
      replies: [
        replyEditable,
        { id: 103 as AnnotationId, text: "Freshly added reply", author: "Alice", date: null, editable: true },
      ],
    };
    const source = createAnnotationSource({
      getPageAnnotations: vi.fn((doc: DocumentId) =>
        Promise.resolve(doc === 1 ? [highlightWithReply] : [updatedHighlight]),
      ),
    });

    const { rerender } = render(
      <NoteDialog
        initial={null}
        annotation={highlightWithReply}
        mode="replies"
        doc={1 as DocumentId}
        page={0}
        source={source}
        allowed
        onSave={vi.fn()}
        onAddReply={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    expect(screen.getAllByTestId("annotation-reply-item")).toHaveLength(1);
    await expectAccessible(document.body);

    rerender(
      <NoteDialog
        initial={null}
        annotation={highlightWithReply}
        mode="replies"
        doc={2 as DocumentId}
        page={0}
        source={source}
        allowed
        onSave={vi.fn()}
        onAddReply={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getAllByTestId("annotation-reply-item")).toHaveLength(2);
    });
    expect(screen.getByText("Freshly added reply")).toBeInTheDocument();
  });
});

describe("ReaderShell deletion notice with replies and focus restoration (B5-08)", () => {
  it("labels delete button with reply count, announces deletion notice, and restores focus after closing replies dialog", async () => {
    const user = userEvent.setup();
    const applyEdit = vi.fn(() => Promise.resolve());
    const annotationsApi = {
      getPageAnnotations: vi.fn((_doc: DocumentId, page: number) =>
        Promise.resolve(page === 0 ? [noteWithReplies, highlightWithReply] : []),
      ),
    };

    render(
      <ReaderShell
        state={{ kind: "open", document: { ...demoDocument, doc: 5 as DocumentId, permissions: ALL_PERMISSIONS } }}
        onOpen={vi.fn()}
        loadingDelayMs={0}
        annotationsApi={annotationsApi}
        editingApi={{
          applyEdit,
          undo: vi.fn(),
          redo: vi.fn(),
          recover: vi.fn(),
          discardRecovered: vi.fn(),
        }}
      />,
    );
    const canvas = screen.getByRole("main");
    Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
    Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
    act(() => canvas.dispatchEvent(new Event("scroll")));

    // Select the highlight and open its replies dialog from its toolbar, then press Escape -> focus returns.
    const hlOutline = await screen.findByRole("button", { name: annotationLabel(highlightWithReply) });
    act(() => hlOutline.focus());
    const hlToolbar = await screen.findByRole("toolbar", { name: annotationLabel(highlightWithReply) });
    const repliesBtn = within(hlToolbar).getByRole("button", { name: rt.openThread(1) });
    await user.click(repliesBtn);
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("Editable reply <img src=x onerror=alert(1)>");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(repliesBtn).toHaveFocus());

    // Select the note with 2 replies: delete button explains "連同 2 則回覆", clicking it announces in status bar.
    const noteOutline = await screen.findByRole("button", { name: annotationLabel(noteWithReplies) });
    act(() => noteOutline.focus());
    const noteToolbar = await screen.findByRole("toolbar", { name: annotationLabel(noteWithReplies) });
    const delBtn = within(noteToolbar).getByRole("button", { name: t.deleteWithReplies(2) });
    await user.click(delBtn);

    expect(applyEdit).toHaveBeenLastCalledWith(5, {
      kind: "deleteAnnotation",
      page: 0,
      annotation: 50,
    });
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.deletedWithReplies(2));
  });
});

describe("SettingsDialog display name (B5-08, ADR 0035)", () => {
  it("shows ADR 0035 explanation, trims & saves valid names, rejects invalid ones, and passes axe", async () => {
    const user = userEvent.setup();
    const saved: Settings[] = [];
    const api: SettingsApi = {
      get: vi.fn().mockResolvedValue(DEFAULT_SETTINGS),
      set: vi.fn((next: Settings) => {
        saved.push(next);
        return Promise.resolve();
      }),
    };

    render(
      <SettingsProvider api={api}>
        <SettingsDialog open onOpenChange={vi.fn()} />
      </SettingsProvider>,
    );

    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent(st.authorNameNote);
    const input = within(dialog).getByLabelText(st.authorNameLabel);
    await expectAccessible(document.body);

    // Valid name saves trimmed immediately.
    await user.type(input, "  王小明  ");
    await waitFor(() => {
      expect(saved[saved.length - 1]?.authorName).toBe("王小明");
    });

    // Whitespace-only clears to "".
    await user.clear(input);
    await user.type(input, "   ");
    await waitFor(() => {
      expect(saved[saved.length - 1]?.authorName).toBe("");
    });

    // Over 64 characters shows alert and does not save the oversized value.
    const callsBefore = saved.length;
    fireEvent.change(input, { target: { value: "a".repeat(LIMITS.maxAuthorNameChars + 1) } });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(
      st.authorNameTooLong(LIMITS.maxAuthorNameChars),
    );
    expect(saved.length).toBe(callsBefore);

    // Invisible bidi control char shows alert and does not save.
    fireEvent.change(input, { target: { value: "Alice\u202eBob" } });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(st.authorNameInvalid);
    expect(saved.length).toBe(callsBefore);
  });
});
