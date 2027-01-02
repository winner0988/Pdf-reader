import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { AnnotationSummaryDialog } from "@/features/export/AnnotationSummaryDialog";
import { AttachmentsPanel } from "@/features/attachments/AttachmentsPanel";
import { CompareDialog } from "@/features/compare/CompareDialog";
import { DeleteBookmarkDialog } from "@/features/outline/DeleteBookmarkDialog";
import { FindPersonalDataDialog } from "@/features/redaction/FindPersonalDataDialog";
import { NoteDialog } from "@/features/annotations/NoteDialog";
import { SignaturesDialog } from "@/features/annotations/SignaturesDialog";
import type { SignaturesApi } from "@/features/annotations/signaturesApi";
import { AnnotationsListPanel } from "@/features/annotations/AnnotationsListPanel";
import { BatchDialog } from "@/features/batch/BatchDialog";
import { InlineTextEditor } from "@/features/annotations/InlineTextEditor";
import { TextBoxToolbar } from "@/features/annotations/TextBoxToolbar";
import { ExportDialog } from "@/features/export/ExportDialog";
import { FlattenDialog } from "@/features/forms/FlattenDialog";
import { ResetFormDialog } from "@/features/forms/ResetFormDialog";
import { BlockedLinkDialog, LinkConfirmDialog } from "@/features/links/LinkDialogs";
import { OutlineTree } from "@/features/outline/OutlineTree";
import { PageMarksDialog } from "@/features/saving/PageMarksDialog";
import { PrintDialog } from "@/features/print/PrintDialog";
import { RecoveryBanner } from "@/features/recovery/RecoveryBanner";
import { BlankPdfDialog } from "@/features/create/BlankPdfDialog";
import { CreatePdfDialog } from "@/features/create/CreatePdfDialog";
import { useClipboardPdf } from "@/features/create/useClipboardPdf";
import { CompressDialog } from "@/features/saving/CompressDialog";
import { SearchableCopyDialog } from "@/features/ocr/SearchableCopyDialog";
import { EncryptDialog } from "@/features/saving/EncryptDialog";
import { PrivacyExportDialog } from "@/features/saving/PrivacyExportDialog";
import { SanitizeDialog } from "@/features/saving/SanitizeDialog";
import { SaveFailedDialog } from "@/features/saving/SaveFailedDialog";
import { SearchAllDialog } from "@/features/textIndex/SearchAllDialog";
import { SensitiveDialog } from "@/features/sensitive/SensitiveDialog";
import { SensitiveSection } from "@/features/sensitive/SensitiveSection";
import { DocumentPropertiesDialog } from "@/features/properties/DocumentPropertiesDialog";
import { SignDialog } from "@/features/signing/SignDialog";
import { UnsavedDialog } from "@/features/saving/UnsavedDialog";
import { demoDocument } from "@/features/shell/demo";
import { SetDefaultFailedDialog } from "@/features/shell/dialogs";
import { StatusBar } from "@/features/shell/StatusBar";
import { tabElementId, tabPanelId, type Tab } from "@/features/tabs/model";
import { TabBar } from "@/features/tabs/TabBar";
import { MovePagesDialog } from "@/features/thumbnails/MovePagesDialog";
import { ReplacePagesDialog } from "@/features/thumbnails/ReplacePagesDialog";
import { SourceLayersDialog } from "@/features/thumbnails/SourceLayersDialog";
import { SourcePasswordDialog } from "@/features/thumbnails/SourcePasswordDialog";
import { UndoPasswordDialog } from "@/features/thumbnails/UndoPasswordDialog";
import { RedactionConfirmDialog } from "@/features/redaction/RedactionConfirmDialog";
import { RedactionPanel } from "@/features/redaction/RedactionPanel";
import { strings } from "@/i18n";
import type { BatchEvent, BlockedAction, DocumentId, FontInfo, LinkPreview, OutlineItem } from "@/ipc/generated/contract";
import { expectAccessible } from "@/test/axe";

/** The page, with whatever a dialog put outside the render container. */
const everything = () => document.body;

const FONTS: FontInfo[] = [
  { id: 1, name: "Arial", family: "Arial", bold: false, italic: false, source: "installed" },
  { id: 2, name: "Arial Bold", family: "Arial", bold: true, italic: false, source: "installed" },
  { id: 3, name: "Microsoft JhengHei", family: "Microsoft JhengHei", bold: false, italic: false, source: "installed" },
];

describe("dialogs", () => {
  it("a note", async () => {
    render(<NoteDialog initial={null} onSave={vi.fn()} onCancel={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("a new inline text box editor and its floating toolbar (#719)", async () => {
    render(
      <div className="relative h-[800px] w-[600px]">
        <InlineTextEditor
          mode="add"
          initialRect={{ x0: 100, y0: 200, x1: 240, y1: 240 }}
          page={{ widthPt: 612, heightPt: 792 }}
          pageIndex={0}
          rotation={0}
          contractRotation="none"
          box={{ top: 0, width: 612, height: 792 }}
          scale={1}
          fonts={FONTS}
          onCommit={() => Promise.resolve(null)}
          onCancel={vi.fn()}
        />
      </div>,
    );
    await screen.findByRole("textbox", { name: strings.annotations.textBoxEditor.label });
    await expectAccessible(everything(), {
      skip: { region: "the inline editor is rendered inside the page canvas landmark in the app" },
    });
  });

  it("an inline text box whose font is gone, with overflow and a problem shown (#719)", async () => {
    render(
      <div className="relative h-[800px] w-[600px]">
        <InlineTextEditor
          mode="edit"
          initialRect={{ x0: 100, y0: 200, x1: 300, y1: 260 }}
          page={{ widthPt: 612, heightPt: 792 }}
          pageIndex={0}
          rotation={0}
          contractRotation="none"
          box={{ top: 0, width: 612, height: 792 }}
          scale={1}
          fonts={FONTS}
          start={{
            text: "Hello 你好",
            font: "Gone Font",
            style: { size: 18, color: { r: 200, g: 30, b: 30 }, align: "center" },
            overflow: true,
            viewOnly: false,
            lineStep: 1200,
          }}
          onCommit={() => Promise.resolve("problem")}
          onCancel={vi.fn()}
        />
      </div>,
    );
    const textarea = await screen.findByRole("textbox", { name: strings.annotations.textBoxEditor.label });
    await userEvent.type(textarea, "{Escape}");
    await screen.findByRole("alert");
    await expectAccessible(everything(), {
      skip: { region: "the inline editor is rendered inside the page canvas landmark in the app" },
    });
  });

  it("the selected text box floating toolbar (#719)", async () => {
    render(
      <div className="relative h-[400px] w-[600px]">
        <TextBoxToolbar
          label={strings.annotations.textBoxSaying("Hello")}
          top={40}
          left={40}
          fonts={FONTS}
          family="Arial"
          bold={false}
          italic={false}
          sizeValue="14"
          color={{ r: 0, g: 0, b: 0 }}
          align="left"
          onFamilyChange={vi.fn()}
          onToggleBold={vi.fn()}
          onToggleItalic={vi.fn()}
          onSizeChange={vi.fn()}
          onColorChange={vi.fn()}
          onAlignChange={vi.fn()}
          onEdit={vi.fn()}
          onDelete={vi.fn()}
        />
      </div>,
    );
    await screen.findByRole("toolbar", { name: strings.annotations.textBoxSaying("Hello") });
    await expectAccessible(everything(), {
      skip: { region: "the floating toolbar is rendered inside the page canvas landmark in the app" },
    });
  });

  it("flattening the form", async () => {
    render(<FlattenDialog onConfirm={vi.fn()} onCancel={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("resetting the form", async () => {
    render(<ResetFormDialog count={3} onConfirm={vi.fn()} onCancel={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("redaction confirmation dialog", async () => {
    render(
      <RedactionConfirmDialog
        open={true}
        summary={{
          marks: 3,
          pages: 2,
          annotations: 1,
          fields: 2,
        }}
        onConfirm={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("a save that failed", async () => {
    render(<SaveFailedDialog failure={{ code: "readOnly" }} onSaveAs={vi.fn()} onClose={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("documents with unsaved changes", async () => {
    render(
      <UnsavedDialog
        names={["報告.pdf", "合約.pdf"]}
        onSave={() => Promise.resolve()}
        onDiscard={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the privacy export", async () => {
    render(
      <PrivacyExportDialog open onOpenChange={vi.fn()} onExport={() => Promise.resolve(false)} onFinished={vi.fn()} />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the document properties dialog (B5-04)", async () => {
    const api = {
      getDocumentProperties: vi.fn(() =>
        Promise.resolve({
          displayName: "sample.pdf",
          fileSize: 1024,
          pageCount: 1,
          pageSizes: [{ widthPt: 595.28, heightPt: 841.89 }],
          format: "PDF 1.7",
          encryptionMethod: null,
          title: "Sample",
          author: "Author",
          subject: null,
          keywords: null,
          creator: null,
          producer: null,
          creationDate: null,
          modDate: null,
          hasXmp: false,
          signaturesCount: 0,
          signaturesTruncated: false,
          attachmentCount: 0,
          security: { scanComplete: true, findings: [], remoteAddresses: [] },
          permissions: {
            print: true,
            printHighQuality: true,
            copy: true,
            modify: true,
            assemble: true,
            annotate: true,
            fillForms: true,
          },
          sensitive: false,
          encrypted: false,
        }),
      ),
      getDocumentFonts: vi.fn(() =>
        Promise.resolve({
          fonts: [{ name: "Arial", subtype: "TrueType", embedded: false }],
          complete: true,
        }),
      ),
      cancel: vi.fn(() => Promise.resolve()),
    };
    render(<DocumentPropertiesDialog open onOpenChange={vi.fn()} doc={1} api={api} />);
    await screen.findByRole("dialog", { name: strings.properties.title });
    await expectAccessible(everything());
  });

  it("the sanitized copy dialog", async () => {
    render(
      <SanitizeDialog
        open
        onOpenChange={vi.fn()}
        doc={1}
        sensitive
        onSanitize={() => Promise.resolve(null)}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the batch, with its choices and with how each file went", async () => {
    let onEvent: (event: BatchEvent) => void = () => {};
    const api = {
      run: vi.fn((_operation: unknown, handler: (event: BatchEvent) => void) => {
        onEvent = handler;
        return { request: 3, done: new Promise<never>(() => {}) };
      }),
      cancel: vi.fn(() => Promise.resolve()),
    };
    const user = userEvent.setup();
    const ocrApi = {
      languages: vi.fn(() =>
        Promise.resolve({
          languages: [
            { code: "chi_tra", bundled: true, bytes: 1000n },
            { code: "eng", bundled: true, bytes: 1000n },
          ],
          automatic: "chi_tra",
        }),
      ),
    };
    render(<BatchDialog open onOpenChange={vi.fn()} api={api} ocrApi={ocrApi} />);
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("radio", { name: strings.batch.encrypt }));
    await expectAccessible(everything());
    await user.click(within(dialog).getByRole("radio", { name: strings.batch.watermark }));
    await expectAccessible(everything());
    await user.click(within(dialog).getByRole("radio", { name: strings.batch.sanitize }));
    await expectAccessible(everything());
    await user.click(within(dialog).getByRole("radio", { name: strings.batch.searchableCopy }));
    await expectAccessible(everything());
    await user.click(within(dialog).getByRole("radio", { name: strings.batch.removeMetadata }));
    await user.click(within(dialog).getByRole("button", { name: strings.batch.start }));
    act(() => {
      onEvent({ kind: "started", files: ["a.pdf", "b.pdf"] });
      onEvent({ kind: "file", index: 0, outcome: { kind: "failed", error: "encrypted" } });
    });
    await expectAccessible(everything());
  });

  it("the encrypted copy", async () => {
    render(<EncryptDialog open onOpenChange={vi.fn()} doc={5} onEncrypt={() => Promise.resolve(false)} onFinished={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the compressed copy", async () => {
    render(<CompressDialog open onOpenChange={vi.fn()} doc={5} onCompress={() => Promise.resolve(null)} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("what came of the compressed copy", async () => {
    const done = { before: 4_194_304, after: 1_048_576, images: 12, changed: 9, partial: false };
    render(<CompressDialog open onOpenChange={vi.fn()} doc={5} onCompress={() => Promise.resolve(done)} />);
    await userEvent.setup().click(await screen.findByRole("button", { name: strings.compress.start }));
    await screen.findByRole("button", { name: strings.compress.close });
    await expectAccessible(everything());
  });

  it("saving a searchable copy: ready, blocked, and done (B4-08)", async () => {
    const ocrApi = {
      languages: vi.fn(() =>
        Promise.resolve({
          languages: [{ code: "chi_tra", bundled: true, bytes: 1000n }],
          automatic: "chi_tra",
        }),
      ),
      importLanguage: vi.fn(),
      removeLanguage: vi.fn(),
      start: vi.fn(() => Promise.resolve()),
      stop: vi.fn(() => Promise.resolve()),
      focus: vi.fn(() => Promise.resolve()),
    };
    const { unmount } = render(
      <SearchableCopyDialog
        open
        onOpenChange={vi.fn()}
        doc={5}
        pageCount={3}
        ocrProgress={{ doc: 5, run: "done", pages: 3, checked: 3, scans: 2, recognised: 2, failed: 0 }}
        ocrApi={ocrApi}
        onSaveSearchable={() =>
          Promise.resolve({
            addedPages: 2,
            skipped: [{ pageIndex: 0, reason: "notScan" }],
          })
        }
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
    await userEvent.setup().click(screen.getByRole("button", { name: strings.ocr.searchable.startSave }));
    await screen.findByRole("button", { name: strings.ocr.searchable.doneButton });
    await expectAccessible(everything());
    unmount();

    render(
      <SearchableCopyDialog
        open
        onOpenChange={vi.fn()}
        doc={5}
        pageCount={3}
        encrypted
        ocrProgress={null}
        ocrApi={ocrApi}
        onSaveSearchable={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("signing a document: ready, with its error, and refused (B3-06)", async () => {
    const api = {
      check: vi.fn(() => Promise.resolve({ kind: "ready" as const, fields: [], cannotCertify: null })),
      chooseFile: vi.fn(() => Promise.resolve({ file: 1, name: "憑證.pfx" })),
      listCertificates: vi.fn(() =>
        Promise.resolve([
          {
            certificate: 1,
            subject: "王小明",
            issuer: "內政部憑證管理中心",
            expires: { year: 2030, month: 5, day: 14 },
            problem: null,
            lastUsed: true,
          },
          {
            certificate: 2,
            subject: "舊憑證",
            issuer: "測試",
            expires: { year: 2020, month: 1, day: 1 },
            problem: "expired" as const,
            lastUsed: false,
          },
        ]),
      ),
      sign: vi.fn(() => Promise.reject({ code: "certificateUnreadable", message: "" })),
      hasLastCertificate: vi.fn(() => Promise.resolve(true)),
      forgetCertificate: vi.fn(() => Promise.resolve()),
    };
    const user = userEvent.setup();
    const { unmount } = render(<SignDialog open onOpenChange={vi.fn()} doc={5} page={1} api={api} />);
    // This computer's certificates, one of them expired.
    await screen.findByText("王小明");
    await expectAccessible(everything());
    await user.click(screen.getByRole("radio", { name: strings.signing.sourceFile }));
    await user.click(await screen.findByRole("button", { name: strings.signing.chooseFile }));
    await screen.findByText("憑證.pfx");
    await expectAccessible(everything());
    await user.type(screen.getByLabelText(strings.signing.passwordLabel), "x");
    await user.click(screen.getByRole("button", { name: strings.signing.start }));
    await screen.findByRole("alert");
    await expectAccessible(everything());
    unmount();

    const signaturesApi = {
      getSignatureImages: vi.fn(() => Promise.resolve([{ id: 1, width: 120, height: 60 }])),
      getSignatureImagePng: vi.fn(() => Promise.resolve([137, 80, 78, 71])),
      addSignatureImage: vi.fn(() => Promise.resolve([{ id: 1, width: 120, height: 60 }])),
      importSignatureImage: vi.fn(() => Promise.resolve(null)),
      removeSignatureImage: vi.fn(() => Promise.resolve([])),
      removeAllSignatureImages: vi.fn(() => Promise.resolve([])),
      prepareSignatureStamp: vi.fn(() => Promise.resolve({ image: 1, width: 120, height: 60 })),
    };
    const withPicture = render(
      <SignDialog open onOpenChange={vi.fn()} doc={5} page={1} api={api} signaturesApi={signaturesApi} />,
    );
    await user.click(await screen.findByRole("checkbox", { name: strings.signing.usePicture }));
    await screen.findByRole("radio", { name: strings.signing.pictureItemLabel(0) });
    await user.click(screen.getByRole("checkbox", { name: strings.signing.certifyLabel }));
    await screen.findByRole("radio", { name: strings.signing.certifyLevels.fillForms.label });
    await expectAccessible(everything());
    withPicture.unmount();

    const cannotCertify = {
      ...api,
      check: vi.fn(() => Promise.resolve({ kind: "ready" as const, fields: [], cannotCertify: "alreadySigned" as const })),
    };
    const signedDoc = render(<SignDialog open onOpenChange={vi.fn()} doc={5} page={1} api={cannotCertify} />);
    await screen.findByText(strings.signing.cannotCertify.alreadySigned);
    await expectAccessible(everything());
    signedDoc.unmount();

    const withFields = {
      ...api,
      check: vi.fn(() =>
        Promise.resolve({
          kind: "ready" as const,
          fields: [
            { field: 10, name: "Approval", pageIndex: 0, visible: true, problem: null },
            { field: 11, name: "Locked", pageIndex: 1, visible: true, problem: "fieldLock" as const },
            { field: 12, name: "Hidden", pageIndex: 1, visible: false, problem: null },
          ],
          cannotCertify: null,
        }),
      ),
    };
    const fieldsDialog = render(
      <SignDialog open onOpenChange={vi.fn()} doc={5} page={1} api={withFields} signaturesApi={signaturesApi} />,
    );
    await screen.findByText(strings.signing.whereTitle);
    await expectAccessible(everything());
    fieldsDialog.unmount();

    const refused = { ...api, check: vi.fn(() => Promise.resolve({ kind: "unsaved" as const })) };
    render(<SignDialog open onOpenChange={vi.fn()} doc={5} page={1} api={refused} />);
    await screen.findByText(strings.signing.unsaved);
    await expectAccessible(everything());
  });

  it("marking a document as sensitive: ready, with the permissions password and its error, and refused", async () => {
    const ready = { check: vi.fn(() => Promise.resolve("ready" as const)), set: vi.fn() };
    const { unmount } = render(
      <SensitiveDialog open onOpenChange={vi.fn()} doc={5} sensitive={false} api={ready} onFinished={vi.fn()} />,
    );
    await screen.findByText(strings.sensitive.ready);
    await expectAccessible(everything());
    unmount();

    const locked = {
      check: vi.fn(() => Promise.resolve("needsPassword" as const)),
      set: vi.fn(() => Promise.reject({ code: "notAllowed", message: "" })),
    };
    const second = render(
      <SensitiveDialog open onOpenChange={vi.fn()} doc={5} sensitive={false} api={locked} onFinished={vi.fn()} />,
    );
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText(strings.sensitive.passwordLabel), "user");
    await user.click(screen.getByRole("button", { name: strings.sensitive.mark }));
    await screen.findByText(strings.sensitive.notOwnerPassword);
    await expectAccessible(everything());
    second.unmount();

    const signed = { check: vi.fn(() => Promise.resolve("signed" as const)), set: vi.fn() };
    render(<SensitiveDialog open onOpenChange={vi.fn()} doc={5} sensitive api={signed} onFinished={vi.fn()} />);
    await screen.findByText(strings.sensitive.signed);
    await expectAccessible(everything());
  });

  it("the PDF made of files, at rest and with a reason it failed", async () => {
    const api = {
      createPdf: vi.fn(() => Promise.reject({ code: "corrupted", message: "" })),
      createBlankPdf: vi.fn(),
      createPdfFromClipboard: vi.fn(),
    };
    render(<CreatePdfDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog");
    await expectAccessible(everything());
    await userEvent.click(within(dialog).getByRole("button", { name: strings.create.start }));
    await within(dialog).findByRole("alert");
    await expectAccessible(everything());
  });

  it("the PDF made of blank pages, with a number of pages that cannot be and a reason it failed", async () => {
    const api = {
      createPdf: vi.fn(),
      createBlankPdf: vi.fn(() => Promise.reject({ code: "unreadable", message: "" })),
      createPdfFromClipboard: vi.fn(),
    };
    render(<BlankPdfDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog");
    await expectAccessible(everything());
    await userEvent.click(within(dialog).getByRole("button", { name: strings.createBlank.start }));
    await within(dialog).findByRole("alert");
    await expectAccessible(everything());
    await userEvent.clear(within(dialog).getByLabelText(strings.createBlank.pages));
    await expectAccessible(everything());
  });

  it("the PDF made of what was copied, with a reason it failed", async () => {
    const api = {
      createPdf: vi.fn(),
      createBlankPdf: vi.fn(),
      createPdfFromClipboard: vi.fn(() => Promise.reject({ code: "clipboardEmpty", message: "" })),
    };
    function Command() {
      const { start, dialog } = useClipboardPdf(api, vi.fn());
      return (
        <>
          <button onClick={start}>start</button>
          {dialog}
        </>
      );
    }
    render(<Command />);
    await userEvent.click(screen.getByRole("button", { name: "start" }));
    await within(await screen.findByRole("dialog")).findByRole("alert");
    await expectAccessible(everything());
  });

  it("the export", async () => {
    const api = { exportPages: vi.fn(), cancel: vi.fn() };
    render(
      <ExportDialog open onOpenChange={vi.fn()} doc={5} pageCount={10} currentPage={3} api={api} onFinished={vi.fn()} />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the print", async () => {
    render(
      <PrintDialog
        open
        onOpenChange={vi.fn()}
        pageCount={10}
        currentPage={3}
        prepare={() => new Promise(() => {})}
        onReady={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("moving pages", async () => {
    render(<MovePagesDialog open onOpenChange={vi.fn()} pageCount={10} moving={2} onMove={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("replacing pages with pages from another file", async () => {
    const { rerender } = render(
      <ReplacePagesDialog
        open
        onOpenChange={vi.fn()}
        first={1}
        count={2}
        sourcePages={5}
        docPages={10}
        onReplace={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
    rerender(
      <ReplacePagesDialog
        open
        onOpenChange={vi.fn()}
        first={1}
        count={2}
        sourcePages={5}
        docPages={10}
        hasLayers
        onReplace={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
    await expectAccessible(everything());
  });

  it("warning before inserting pages from a file with layers", async () => {
    render(<SourceLayersDialog open onConfirm={vi.fn()} onCancel={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the password of a file whose pages are taken in, and when it was wrong", async () => {
    const { rerender } = render(<SourcePasswordDialog open wrong={false} onSubmit={vi.fn()} onCancel={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
    rerender(<SourcePasswordDialog open wrong onSubmit={vi.fn()} onCancel={vi.fn()} />);
    await expectAccessible(everything());
  });

  it("the password that an undo needs, and when it was wrong", async () => {
    const { rerender } = render(<UndoPasswordDialog open wrong={false} onUndo={vi.fn()} onCancel={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
    rerender(<UndoPasswordDialog open wrong onUndo={vi.fn()} onCancel={vi.fn()} />);
    await expectAccessible(everything());
  });

  it("the default reader that could not be set", async () => {
    render(<SetDefaultFailedDialog open onOpenChange={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the annotation summary", async () => {
    const api = { exportAnnotationSummary: vi.fn() };
    render(<AnnotationSummaryDialog doc={5} api={api} onClose={vi.fn()} onFinished={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("page marks and bates numbering", async () => {
    render(
      <PageMarksDialog
        open
        onOpenChange={vi.fn()}
        doc={5}
        totalPages={10}
        onPageMarksCopy={vi.fn()}
        onFinished={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("search in all documents", async () => {
    const api = { search: vi.fn(), cancel: vi.fn(), open: vi.fn(), status: vi.fn(), clear: vi.fn() };
    render(<SearchAllDialog open onOpenChange={vi.fn()} api={api} onOpened={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("comparing text between tabs", async () => {
    const api = { compareText: vi.fn(), exportCompareText: vi.fn() };
    render(
      <CompareDialog
        open
        onOpenChange={vi.fn()}
        currentDoc={1}
        otherTabs={[{ tab: 2, doc: 2, displayName: "合約2.pdf", copyAllowed: true }]}
        api={api}
        onJumpToPage={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("find personal data dialog", async () => {
    render(
      <FindPersonalDataDialog
        open
        onOpenChange={vi.fn()}
        doc={1}
        annotationsApi={{ findPersonalData: vi.fn(), getPageAnnotations: vi.fn() }}
        onAddRedactions={vi.fn()}
        onJumpToPage={vi.fn()}
      />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("deleting a bookmark with children", async () => {
    render(<DeleteBookmarkDialog open onConfirm={vi.fn()} onCancel={vi.fn()} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("the dangerous attachment warning dialog", async () => {
    const item = {
      id: 1,
      name: "evil.exe",
      size: 1024,
      extension: ".exe",
      isDangerous: true,
      description: null,
      source: { type: "document" as const },
    };
    const api = { getAttachments: vi.fn().mockResolvedValue([item]), saveAttachment: vi.fn() };
    render(<AttachmentsPanel doc={1} api={api} />);
    const saveBtn = await screen.findByTestId("save-attachment-button");
    await userEvent.click(saveBtn);
    await screen.findByTestId("danger-confirm-dialog");
    await expectAccessible(everything());
  });

  it("dialog closes on Escape key", async () => {
    const onCancel = vi.fn();
    render(<DeleteBookmarkDialog open onConfirm={vi.fn()} onCancel={onCancel} />);
    await screen.findByRole("dialog");
    await userEvent.keyboard("{Escape}");
    expect(onCancel).toHaveBeenCalled();
  });
});

describe("links", () => {
  const web = (uri: string, more: Partial<LinkPreview> = {}): LinkPreview => ({
    uri,
    opens: uri,
    host: "example.invalid",
    asciiHost: null,
    ...more,
  });

  it("the confirmation, plain and with warnings", async () => {
    const onOpen = () => Promise.resolve();
    const { rerender } = render(
      <LinkConfirmDialog preview={web("https://example.invalid/docs")} onOpen={onOpen} onClose={vi.fn()} />,
    );
    await screen.findByRole("dialog");
    await expectAccessible(everything());
    const lookalike = web("https://аpple.example.invalid/‮fdp.exe", {
      host: "аpple.example.invalid",
      asciiHost: "xn--pple-43d.example.invalid",
    });
    rerender(<LinkConfirmDialog preview={lookalike} onOpen={onOpen} onClose={vi.fn()} />);
    await expectAccessible(everything());
  });

  it("a link that was blocked, for every reason", async () => {
    const actions: BlockedAction[] = [
      "launch",
      "remoteGoTo",
      "embeddedGoTo",
      "javaScript",
      "submitForm",
      "importData",
      "localFile",
      "networkShare",
      "other",
    ];
    const { rerender } = render(<BlockedLinkDialog action="launch" content="calc.exe" onClose={vi.fn()} />);
    await screen.findByRole("dialog");
    for (const action of actions) {
      rerender(<BlockedLinkDialog action={action} content={action === "other" ? null : "x"} onClose={vi.fn()} />);
      await expectAccessible(everything());
    }
  });
});

describe("what the window shows", () => {
  it("the recovery offer, in each of its four cases", async () => {
    for (const recovery of ["available", "partial", "lost", "stale"] as const) {
      const { unmount } = render(
        <RecoveryBanner recovery={recovery} busy={false} onRestore={vi.fn()} onDiscard={vi.fn()} onLater={vi.fn()} />,
      );
      await expectAccessible(everything());
      unmount();
    }
  });

  it("the tabs, whatever each one holds", async () => {
    const tabs: Tab[] = [
      { tab: 1, displayName: "報告.pdf", content: { kind: "open", document: demoDocument, hasOutline: true } },
      { tab: 2, displayName: "合約.pdf", content: { kind: "loading" } },
      { tab: 3, displayName: "機密.pdf", content: { kind: "password", wrong: false, canRemember: true, rememberedFailed: false } },
      { tab: 4, displayName: "壞掉.pdf", content: { kind: "error", code: "corrupted" } },
    ];
    // The window's own panels hold the reader; here they only have to be what the tabs point to.
    render(
      <>
        <TabBar tabs={tabs} active={1} onActivate={vi.fn()} onClose={vi.fn()} onOpen={vi.fn()} />
        {tabs.map(({ tab }) => (
          <div key={tab} role="tabpanel" id={tabPanelId(tab)} aria-labelledby={tabElementId(tab)} hidden />
        ))}
      </>,
    );
    await expectAccessible(everything());
  });

  it("the status bar, with a hint, a restriction and the recognition of text", async () => {
    render(
      <StatusBar
        document={{ displayName: "報告.pdf", currentPage: 2, pageCount: 10, zoom: "fitWidth" }}
        hoverTarget="https://example.invalid/"
        hint="這份文件不允許複製文字"
        restriction="已限制：不可複製、不可列印"
        ocr={{ text: strings.ocr.running(3, 8), onStop: vi.fn() }}
        ocrNote={strings.ocr.pageNote}
        sensitive
        capture="on"
      />,
    );
    await expectAccessible(everything());
  });

  it("the status bar, when Windows would not keep the window out of screen captures (B3-13)", async () => {
    render(
      <StatusBar
        document={{ displayName: "報告.pdf", currentPage: 2, pageCount: 10, zoom: "fitWidth" }}
        sensitive
        capture="failed"
      />,
    );
    await expectAccessible(everything());
  });

  it("the list of files marked as sensitive", async () => {
    const api = {
      list: vi.fn(() =>
        Promise.resolve([
          { id: 1, displayName: "合約.pdf", open: true },
          { id: 2, displayName: "薪資.pdf", open: false },
        ]),
      ),
      remove: vi.fn(),
    };
    render(<SensitiveSection api={api} />);
    await screen.findByText("合約.pdf");
    await expectAccessible(everything());
  });

  it("the outline", async () => {
    const page = (pageIndex: number) => ({ kind: "page" as const, pageIndex, x: null, y: null });
    const items: OutlineItem[] = [
      { id: 1, title: "第一章", depth: 0, target: page(0) },
      { id: 2, title: "第一節", depth: 1, target: page(1) },
      { id: 3, title: "第二章", depth: 0, target: page(3) },
      { id: 4, title: "網站", depth: 0, target: { kind: "uri", uri: "https://example.invalid/" } },
      { id: 5, title: "已封鎖", depth: 0, target: { kind: "blocked", action: "launch", target: "calc.exe" } },
    ];
    render(<OutlineTree items={items} currentPage={1} onJumpToPage={vi.fn()} onOpenLink={vi.fn()} />);
    await expectAccessible(everything(), {
      skip: { region: "the tree is shown without the sidebar that has it in the window" },
    });
  });

  it("the outline with bookmark editing: renaming, and the question before deleting (B3-17)", async () => {
    const page = (pageIndex: number) => ({ kind: "page" as const, pageIndex, x: null, y: null });
    const items: OutlineItem[] = [
      { id: 1, title: "第一章", depth: 0, target: page(0) },
      { id: 2, title: "第一節", depth: 1, target: page(1) },
    ];
    const editing = { allowed: true, apply: vi.fn().mockResolvedValue(undefined) };
    render(<OutlineTree items={items} currentPage={1} onJumpToPage={vi.fn()} editing={editing} />);
    const user = userEvent.setup();
    const skip = { region: "the tree is shown without the sidebar that has it in the window" };

    await user.click(screen.getByRole("treeitem", { name: "第一節" }));
    await user.keyboard("{F2}");
    await expectAccessible(everything(), { skip });

    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("treeitem", { name: /第一章/ }));
    await user.keyboard("{Delete}");
    await expectAccessible(everything(), { skip });
  });

  it("the redaction panel", async () => {
    const marks = [
      {
        page: 0,
        annotation: {
          id: 1,
          kind: "redaction" as const,
          rect: { x0: 10, y0: 10, x1: 100, y1: 100 },
          color: null,
          text: null,
          picture: null,
          lineEnds: null,
          vertices: null,
          shapeCloudy: false,
          shapeColor: null,
          shapeWidth: null,
          replies: [],
        },
      },
    ];
    render(
      <RedactionPanel
        marks={marks}
        onDeleteMark={vi.fn()}
        onDeleteAll={vi.fn()}
        onApply={vi.fn()}
        onJumpToPage={vi.fn()}
      />,
    );
    await expectAccessible(everything(), {
      skip: { region: "the panel is shown without the sidebar that has it in the window" },
    });
  });

  it("the annotations list panel", async () => {
    render(
      <AnnotationsListPanel
        doc={1 as DocumentId}
        allowed
        onEdit={vi.fn()}
        api={{
          getAnnotationSummary: vi.fn().mockResolvedValue({
            items: [
              {
                id: 1,
                pageIndex: 0,
                kind: "note",
                rect: { x0: 10, y0: 10, x1: 30, y1: 30 },
                text: "附註內容",
                author: "Reviewer A",
                replies: [
                  {
                    id: 10,
                    text: "第一則回覆",
                    author: "Bob",
                    date: null,
                    editable: true,
                  },
                ],
              },
              {
                id: 2,
                pageIndex: 1,
                kind: "highlight",
                rect: { x0: 10, y0: 10, x1: 100, y1: 30 },
                text: "高亮標記",
                replies: [],
              },
            ],
            truncated: false,
          }),
        }}
        delayMs={0}
      />,
    );
    await screen.findByRole("list", { name: "註解" });
    await expectAccessible(everything(), {
      skip: { region: "the panel is shown without the sidebar that has it in the window" },
    });
  });

  it("signatures dialog without saved signatures", async () => {
    const api: SignaturesApi = {
      getSignatureImages: vi.fn().mockResolvedValue([]),
      getSignatureImagePng: vi.fn().mockResolvedValue([]),
      addSignatureImage: vi.fn().mockResolvedValue([]),
      importSignatureImage: vi.fn().mockResolvedValue([]),
      removeSignatureImage: vi.fn().mockResolvedValue([]),
      removeAllSignatureImages: vi.fn().mockResolvedValue([]),
      prepareSignatureStamp: vi.fn().mockResolvedValue({ id: 1, width: 100, height: 50, png: [] }),
    };
    render(<SignaturesDialog open onOpenChange={vi.fn()} api={api} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });

  it("signatures dialog with saved signatures", async () => {
    const api: SignaturesApi = {
      getSignatureImages: vi.fn().mockResolvedValue([{ id: 1, width: 100, height: 50 }]),
      getSignatureImagePng: vi.fn().mockResolvedValue([137, 80, 78, 71]),
      addSignatureImage: vi.fn().mockResolvedValue([]),
      importSignatureImage: vi.fn().mockResolvedValue([]),
      removeSignatureImage: vi.fn().mockResolvedValue([]),
      removeAllSignatureImages: vi.fn().mockResolvedValue([]),
      prepareSignatureStamp: vi.fn().mockResolvedValue({ id: 1, width: 100, height: 50, png: [] }),
    };
    render(<SignaturesDialog open onOpenChange={vi.fn()} api={api} doc={1 as unknown as DocumentId} />);
    await screen.findByRole("dialog");
    await expectAccessible(everything());
  });
});
