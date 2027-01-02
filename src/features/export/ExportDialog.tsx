import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { ExportApi, ExportJob } from "@/features/export/api";
import { formatPageList, pagesInRange, type PrintRange } from "@/features/print/range";
import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import { LIMITS, type DocumentId, type ExportFormat, type OcrProgress } from "@/ipc/generated/contract";

type ExportDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  doc: DocumentId;
  pageCount: number;
  currentPage: number;
  /** The document is encrypted: it cannot be saved as PDF files (B2-06). */
  encrypted?: boolean;
  /** Pages (0-based) to save as a PDF file, chosen in the thumbnails: the dialog opens with them. */
  preset?: number[] | null;
  api: ExportApi;
  /** The export ended: what to tell the user (how many pages were written). */
  onFinished: (message: string) => void;
  /**
   * What recognising the document's scanned pages (OCR) has found so far: a Markdown export
   * recognises scans by default unless it is known that the document has none (ADR 0040, #855).
   */
  ocrProgress?: OcrProgress | null;
};

/** Whether the pages were all looked at for scans and none was found. */
function knownToHaveNoScans(progress: OcrProgress | null | undefined): boolean {
  return progress != null && progress.pages > 0 && progress.checked >= progress.pages && progress.scans === 0;
}

type Problem = "invalid" | "tooMany" | "perFile" | "tooManyFiles" | "noTables" | "tablesTooLarge" | "failed";

const RESOLUTIONS = [72, 150, 300];

/**
 * Chooses what to export (B2-04, #111, B2-06, B3-02, #964): the text, a Word document, the tables
 * as an Excel workbook, page images (PNG or JPG) or PDF files (the pages as one file, or so many
 * pages to a file), and which pages. The main process then asks where, in the system's dialog, and
 * writes the files; this dialog shows the progress.
 */
export function ExportDialog({
  open,
  onOpenChange,
  doc,
  pageCount,
  currentPage,
  encrypted = false,
  preset = null,
  api,
  onFinished,
  ocrProgress = null,
}: ExportDialogProps) {
  const t = strings.export;
  const [kind, setKind] = useState<ExportFormat["kind"]>("text");
  const [keepLayout, setKeepLayout] = useState(true);
  const keepLayoutNoteId = useId();
  const textOnlyNoteId = useId();
  const xlsxNoteId = useId();
  const [recognise, setRecognise] = useState(() => !knownToHaveNoScans(ocrProgress));
  const recogniseId = useId();
  const [dpi, setDpi] = useState(150);
  const [perFile, setPerFile] = useState("10");
  const perFileLabelId = useId();
  const [range, setRange] = useState<PrintRange["kind"]>("all");
  const [text, setText] = useState("");
  const [problem, setProblem] = useState<Problem | null>(null);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  /** From "匯出…" until the export ends (the system's dialog comes first). */
  const [active, setActive] = useState(false);
  const running = useRef<ExportJob | null>(null);
  const written = useRef(0);
  const pdf = kind === "pdf" || kind === "pdfEvery";
  const formatId = useId();
  const rangeId = useId();
  const pagesId = useId();
  const problemId = useId();

  // Every time it opens, it starts over.
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setRange(preset ? "pages" : "all");
      setText(preset ? formatPageList(preset) : "");
      if (preset) setKind("pdf");
      setProblem(null);
      setProgress(null);
      setKeepLayout(true);
      setRecognise(!knownToHaveNoScans(ocrProgress));
    }
  }
  useEffect(
    () => () => {
      if (running.current) void api.cancel(running.current.request);
    },
    [api],
  );

  const close = () => {
    if (running.current) void api.cancel(running.current.request);
    onOpenChange(false);
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (active) return;
    const chosen: PrintRange = range === "pages" ? { kind: "pages", text } : { kind: range };
    // A PDF file takes its pages by reference: as many as a document has.
    const result = pagesInRange(chosen, pageCount, currentPage, pdf ? LIMITS.maxPageCount : LIMITS.maxExportPages);
    if ("error" in result) {
      setProblem(result.error);
      return;
    }
    let format: ExportFormat;
    if (kind === "pdfEvery") {
      const count = /^\d+$/.test(perFile.trim()) ? Number(perFile.trim()) : 0;
      if (count < 1) {
        setProblem("perFile");
        return;
      }
      if (Math.ceil(result.pages.length / count) > LIMITS.maxSplitFiles) {
        setProblem("tooManyFiles");
        return;
      }
      format = { kind: "pdfEvery", count };
    } else if (kind === "png" || kind === "jpg") {
      format = { kind, dpi };
    } else if (kind === "docx") {
      format = { kind, keepLayout };
    } else if (kind === "markdown") {
      format = { kind, recognise };
    } else {
      format = { kind };
    }
    setProblem(null);
    written.current = 0;
    const files = format.kind === "pdfEvery" ? Math.ceil(result.pages.length / format.count) : 1;
    const job = api.exportPages(doc, result.pages, format, (done, total) => {
      written.current = done;
      setProgress({ done, total });
    });
    running.current = job;
    setActive(true);
    job.done.then(
      (exported) => {
        running.current = null;
        setActive(false);
        setProgress(null);
        // Null: the user closed the system's dialog; this one stays for another try.
        if (exported) {
          onOpenChange(false);
          const pages = result.pages.length;
          const scans = exported.scansNotRecognised;
          onFinished(
            format.kind === "pdfEvery"
              ? t.splitDone(files, pages)
              : scans > 0
                ? t.doneWithScans(pages, scans)
                : t.done(pages),
          );
        }
      },
      (error: unknown) => {
        running.current = null;
        setActive(false);
        setProgress(null);
        const code = errorCodeOf(error);
        if (code === "cancelled") {
          onOpenChange(false);
          // One file, written whole or not at all.
          const oneFile = kind === "text" || kind === "docx" || kind === "xlsx" || kind === "markdown";
          onFinished(t.stopped(oneFile ? 0 : written.current));
        } else {
          setProblem(
            code === "noTables"
              ? "noTables"
              : kind === "xlsx" && code === "limitExceeded"
                ? "tablesTooLarge"
                : "failed",
          );
        }
      },
    );
  };

  /** Another format: what was wrong with the last one is not wrong with it. */
  const choose = (next: ExportFormat["kind"]) => {
    if (next === kind) return;
    setKind(next);
    setProblem(null);
  };

  const message =
    problem === "invalid"
      ? strings.print.invalid(pageCount)
      : problem === "tooMany"
        ? t.tooMany(pdf ? LIMITS.maxPageCount : LIMITS.maxExportPages)
        : problem === "perFile"
          ? t.perFileInvalid
          : problem === "tooManyFiles"
            ? t.tooManyFiles(LIMITS.maxSplitFiles)
            : problem === "noTables"
              ? t.noTables
              : problem === "tablesTooLarge"
                ? t.tablesTooLarge
                : problem === "failed"
                  ? t.failed
                  : null;

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? onOpenChange(true) : close())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.note}</DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="space-y-4">
          <fieldset disabled={active} className="space-y-2 text-sm">
            <legend id={formatId} className="font-medium">
              {t.format}
            </legend>
            <label className="flex items-center gap-2">
              <input type="radio" name="format" checked={kind === "text"} onChange={() => choose("text")} />
              {t.text}
            </label>
            <label className="flex items-center gap-2">
              <input type="radio" name="format" checked={kind === "docx"} onChange={() => choose("docx")} />
              {t.docx}
            </label>
            {kind === "docx" && (
              <div className="space-y-1.5 pl-6" role="radiogroup" aria-label={t.docxLayoutLabel}>
                <p className="text-xs text-muted-foreground">{t.docxNote}</p>
                <label className="flex items-center gap-2">
                  <input
                    type="radio"
                    name="docxLayout"
                    aria-describedby={keepLayoutNoteId}
                    checked={keepLayout}
                    onChange={() => setKeepLayout(true)}
                  />
                  {t.docxKeepLayout}
                </label>
                <p id={keepLayoutNoteId} className="pl-6 text-xs text-muted-foreground">
                  {t.docxKeepLayoutNote}
                </p>
                <label className="flex items-center gap-2">
                  <input
                    type="radio"
                    name="docxLayout"
                    aria-describedby={textOnlyNoteId}
                    checked={!keepLayout}
                    onChange={() => setKeepLayout(false)}
                  />
                  {t.docxTextOnly}
                </label>
                <p id={textOnlyNoteId} className="pl-6 text-xs text-muted-foreground">
                  {t.docxTextOnlyNote}
                </p>
              </div>
            )}
            <label className="flex items-center gap-2">
              <input
                type="radio"
                name="format"
                aria-describedby={kind === "xlsx" ? xlsxNoteId : undefined}
                checked={kind === "xlsx"}
                onChange={() => choose("xlsx")}
              />
              {t.xlsx}
            </label>
            {kind === "xlsx" && (
              <p id={xlsxNoteId} className="pl-6 text-xs text-muted-foreground">
                {t.xlsxNote}
              </p>
            )}
            <label className="flex items-center gap-2">
              <input type="radio" name="format" checked={kind === "markdown"} onChange={() => choose("markdown")} />
              {t.markdown}
            </label>
            {kind === "markdown" && (
              <>
                <p className="pl-6 text-xs text-muted-foreground">{t.markdownNote}</p>
                <label className="flex items-center gap-2 pl-6">
                  <input
                    type="checkbox"
                    aria-describedby={recogniseId}
                    checked={recognise}
                    onChange={(event) => setRecognise(event.target.checked)}
                  />
                  {t.recogniseScans}
                </label>
                <p id={recogniseId} className="pl-12 text-xs text-muted-foreground">
                  {t.recogniseScansNote}
                </p>
              </>
            )}
            <label className="flex items-center gap-2">
              <input type="radio" name="format" checked={kind === "png"} onChange={() => choose("png")} />
              {t.png}
            </label>
            <label className="flex items-center gap-2">
              <input type="radio" name="format" checked={kind === "jpg"} onChange={() => choose("jpg")} />
              {t.jpg}
            </label>
            <label className="flex items-center gap-2">
              <input
                type="radio"
                name="format"
                disabled={encrypted}
                checked={kind === "pdf"}
                onChange={() => choose("pdf")}
              />
              {t.pdf}
            </label>
            <div className="flex items-center gap-2">
              <input
                type="radio"
                name="format"
                aria-labelledby={perFileLabelId}
                disabled={encrypted}
                checked={kind === "pdfEvery"}
                onChange={() => choose("pdfEvery")}
              />
              <span id={perFileLabelId}>{t.pdfEvery}</span>
              <input
                type="text"
                inputMode="numeric"
                aria-label={t.perFile}
                aria-invalid={problem === "perFile" || problem === "tooManyFiles"}
                aria-describedby={message ? problemId : undefined}
                disabled={encrypted}
                className="h-8 w-16 rounded-md border border-input bg-background px-2 outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 disabled:opacity-50"
                value={perFile}
                onFocus={() => choose("pdfEvery")}
                onChange={(event) => {
                  choose("pdfEvery");
                  setPerFile(event.target.value);
                  setProblem(null);
                }}
              />
            </div>
            {encrypted && <p className="pl-6 text-xs text-muted-foreground">{t.encryptedNote}</p>}
            {/* The images' resolution, PNG or JPG alike. */}
            <div className="flex items-center gap-2 pl-6">
              <select
                aria-label={t.resolution}
                className="h-8 rounded-md border border-input bg-background px-2 disabled:opacity-50"
                disabled={kind !== "png" && kind !== "jpg"}
                value={dpi}
                onChange={(event) => setDpi(Number(event.target.value))}
              >
                {RESOLUTIONS.map((value) => (
                  <option key={value} value={value}>
                    {t.dpi(value)}
                  </option>
                ))}
              </select>
            </div>
          </fieldset>
          <fieldset disabled={active} className="space-y-2 text-sm">
            <legend id={rangeId} className="font-medium">
              {t.range}
            </legend>
            <label className="flex items-center gap-2">
              <input type="radio" name="range" checked={range === "all"} onChange={() => setRange("all")} />
              {strings.print.all(pageCount)}
            </label>
            <label className="flex items-center gap-2">
              <input type="radio" name="range" checked={range === "current"} onChange={() => setRange("current")} />
              {strings.print.current(currentPage)}
            </label>
            <div className="flex items-center gap-2">
              <input
                type="radio"
                name="range"
                aria-labelledby={pagesId}
                checked={range === "pages"}
                onChange={() => setRange("pages")}
              />
              <span id={pagesId}>{strings.print.pages}</span>
              <input
                type="text"
                aria-labelledby={pagesId}
                aria-invalid={problem === "invalid"}
                aria-describedby={message ? problemId : undefined}
                placeholder={strings.print.pagesPlaceholder}
                className="h-8 w-44 rounded-md border border-input bg-background px-2 outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20"
                value={text}
                onFocus={() => setRange("pages")}
                onChange={(event) => {
                  setRange("pages");
                  setText(event.target.value);
                  setProblem(null);
                }}
              />
            </div>
          </fieldset>
          {message && (
            <p id={problemId} role="alert" className="text-sm text-destructive">
              {message}
            </p>
          )}
          {progress && (
            <p role="status" className="text-sm text-muted-foreground">
              {t.progress(progress.done, progress.total)}
            </p>
          )}
          <DialogFooter>
            {active ? (
              <Button type="button" variant="outline" onClick={close}>
                {t.stop}
              </Button>
            ) : (
              <>
                <Button type="button" variant="outline" onClick={close}>
                  {t.cancel}
                </Button>
                <Button type="submit">{t.start}</Button>
              </>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
