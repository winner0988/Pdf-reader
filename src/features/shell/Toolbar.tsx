import {
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronDown,
  ChevronLeft,
  Circle,
  Eraser,
  FolderOpen,
  LineSquiggle,
  Link2,
  Minus,
  MoreHorizontal,
  PanelLeft,
  Highlighter,
  Pencil,
  Pentagon,
  Plus,
  RotateCcw,
  RotateCw,
  Search,
  Square,
  Stamp,
  Strikethrough,
  TextCursorInput,
  Type,
  Underline,
  Volume2,
  Waypoints,
  X,
} from "lucide-react";
import { useId, useState, type Ref } from "react";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { createCommands } from "@/features/commands/registry";
import type { Command, CommandId } from "@/features/commands/types";
import { IconButton } from "@/features/shell/IconButton";
import { ZOOM_LEVELS, type Zoom } from "@/features/shell/model";
import { INK_COLORS, INK_SWATCH, INK_WIDTHS, STAMPS, SYMBOLS, shapeSupportsCloudy, type ShapeToolKind } from "@/features/annotations/tools";
import type { HighlightColor, InkColor, InkWidth, StampName, SymbolKind } from "@/ipc/generated/contract";
import type { ThemePreference } from "@/features/theme/useTheme";
import type { PageLayoutMode } from "@/features/viewer/layout";
import { strings } from "@/i18n";

const t = strings.toolbar;

export type ToolbarProps = {
  document: { pageCount: number; currentPage: number; zoom: Zoom; pageLabels?: string[] } | null;
  sidebarOpen: boolean;
  searchOpen: boolean;
  readAloudOpen?: boolean;
  theme: ThemePreference;
  layoutMode?: PageLayoutMode;
  onLayoutModeChange?: (mode: PageLayoutMode) => void;
  continuous?: boolean;
  onContinuousChange?: (continuous: boolean) => void;
  pageInputRef?: Ref<HTMLInputElement>;
  onHint?: (text: string) => void;
  canGoBack?: boolean;
  canGoForward?: boolean;
  onGoBack?: () => void;
  onGoForward?: () => void;
  onToggleSidebar: () => void;
  onOpen: () => void;
  onGoToPage: (page: number) => void;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onZoomChange: (zoom: Zoom) => void;
  onRotate: (direction: 1 | -1) => void;
  onSearch: () => void;
  /** Opens or closes the Read Aloud control bar (B6-14, #599). */
  onReadAloud?: () => void;
  onThemeChange: (theme: ThemePreference) => void;
  onShowShortcuts: () => void;
  onShowAbout: () => void;
  /** Whether the window is in full-screen mode (B4-03). */
  fullscreen?: boolean;
  onToggleFullscreen?: () => void;
  /** Opens the settings (B2-12); without it the menu has no settings item. */
  onShowSettings?: () => void;
  onSetDefault: () => void;
  /** Prints the open document (MVP-17); without it the menu item is disabled. */
  onPrint?: () => void;
  /** The document's author forbids printing (MVP-19): the menu item says so. */
  printBlocked?: boolean;
  /** Shows the document properties dialog (B5-04); without it the menu item is disabled. */
  onDocumentProperties?: () => void;
  /** Runs the read-only PDF accessibility check dialog (B8-04, #834); without it the menu item is disabled. */
  onAccessibilityCheck?: () => void;
  /** Saves the open document's changes (B2-02); without it (nothing to save) the item is disabled. */
  onSave?: () => void;
  /** Saves the open document as another file (B2-02). */
  onSaveAs?: () => void;
  /** Makes a PDF of files (B3-03); without it (demo data, tests) the menu item is disabled. */
  onCreatePdf?: () => void;
  /** Creates a PDF from a WIA scanner (B7-07, #689); without it (demo data, tests) the menu item is disabled. */
  onScanCreatePdf?: () => void;
  onMergePdfs?: () => void;
  /** Undoes the last edit, or makes the last undone one again (B2-05); without them the items are disabled. */
  onUndo?: () => void;
  onRedo?: () => void;
  /** Exports the open document's text or pages (B2-04); without it the menu item is disabled. */
  onExport?: () => void;
  /** The document's author forbids copying, which covers exporting (MVP-19). */
  exportBlocked?: boolean;
  /** Writes a summary of the annotations (B3-18); without it the menu item is disabled. */
  onExportAnnotations?: () => void;
  /** The document's author forbids copying, which covers the text a summary lists (B3-18). */
  exportAnnotationsBlocked?: boolean;
  /** Writes annotations as an XFDF file (#446); without it the menu item is disabled. */
  onExportXfdf?: () => void;
  /** The document's author forbids copying, which covers XFDF export (MVP-19). */
  exportXfdfBlocked?: boolean;
  /** Imports annotations from an XFDF file (#447, ADR 0033); without it the menu item is disabled. */
  onImportXfdf?: () => void;
  /** The document's author forbids annotating, which covers XFDF import (MVP-19). */
  importXfdfBlocked?: boolean;
  /** Compares text with another open tab (B3-24, E9); without it the menu item is disabled. */
  onCompareText?: () => void;
  /** Why comparing text is blocked (e.g. only one tab open or copying forbidden). */
  compareTextBlocked?: string;
  /** Compares visual appearance with another open tab (B5-14, #451); without it the menu item is disabled. */
  onCompareVisual?: () => void;
  /** Why comparing visual appearance is blocked (e.g. only one tab open). */
  compareVisualBlocked?: string;
  /** Writes a copy without metadata (B2-03); without it the menu item is disabled. */
  onPrivacyExport?: () => void;
  /** An encrypted document has no privacy export (B2-03): the menu item says so. */
  privacyExportBlocked?: boolean;
  /** Writes a sanitized copy without active content (B3-15); without it the menu item is disabled. */
  onSanitizeCopy?: () => void;
  /** An encrypted or signed document has no sanitized copy (B3-15): the menu item says why. */
  sanitizeCopyBlocked?: string;
  /** Writes a copy with page marks (B3-16); without it the menu item is disabled. */
  onPageMarks?: () => void;
  /** An encrypted document has no page marks copy (B3-16): the menu item says so. */
  pageMarksBlocked?: boolean;
  /** Adds a watermark to the document (B6-06); without it the menu item is disabled. */
  onWatermark?: () => void;
  /** A signed document or modify-disallowed document cannot have a watermark: the menu item says why. */
  watermarkBlocked?: string;
  /** Writes an encrypted copy (B2-15); without it the menu item is disabled. */
  onEncryptCopy?: () => void;
  /** Does one thing to many files (B3-04); without it (demo data, tests) the menu item is disabled. */
  onBatch?: () => void;
  /** Searches every document opened before (B3-21); without it (demo data, tests) the menu item is disabled. */
  onSearchAll?: () => void;
  /** An encrypted or signed document has no encrypted copy (B2-15): the menu item says why. */
  encryptCopyBlocked?: string;
  /** Writes a copy of an encrypted document without its password (docs/architecture/decrypt-copy.md). */
  onDecryptCopy?: () => void;
  /** An unencrypted or signed document has no decrypted copy: the menu item says why. */
  decryptCopyBlocked?: string;
  /** Forgets the password the app remembers for this file (B2-26); given only when there is one. */
  onForgetPassword?: () => void;
  /** Writes a copy whose pictures are compressed (B3-01); without it the menu item is disabled. */
  onCompressImages?: () => void;
  /** An encrypted or signed document has no compressed copy (B3-01): the menu item says why. */
  compressImagesBlocked?: string;
  /** Signs the document into a copy (B3-06); without it the menu item is disabled. */
  onSign?: () => void;
  /** An encrypted document is not signed (B3-06): the menu item says so. */
  signBlocked?: boolean;
  /**
   * Marks the selected text with the highlighter in the color it used last (B2-07); without a
   * click handler (no text is selected, or the author does not allow annotating) the button is
   * disabled.
   */
  highlight?: { color: HighlightColor; onClick?: () => void };
  /**
   * Marks the selected text with an underline in the color it used last; without a click handler
   * (no text is selected, or the author does not allow annotating) the button is disabled.
   */
  underline?: { color: HighlightColor; onClick?: () => void };
  /**
   * Marks the selected text with a strikeout in the color it used last; without a click handler
   * (no text is selected, or the author does not allow annotating) the button is disabled.
   */
  strikeOut?: { color: HighlightColor; onClick?: () => void };
  /**
   * Marks the selected text with a squiggly line in the color it used last; without a click handler
   * (no text is selected, or the author does not allow annotating) the button is disabled.
   */
  squiggly?: { color: HighlightColor; onClick?: () => void };
  /**
   * The pen (B2-08): turned on or off with its button, in the color and thickness the menu next
   * to it says. Without a toggle (the author does not allow annotating) the button is disabled.
   */
  pen?: {
    active: boolean;
    color: InkColor;
    width: InkWidth;
    onToggle?: () => void;
    onColor: (color: InkColor) => void;
    onWidth: (width: InkWidth) => void;
  };
  /**
   * The shape tool (B4-05, B7-10): rectangle, ellipse, line, arrow, polygon, polyLine.
   */
  shape?: {
    active: boolean;
    kind: ShapeToolKind;
    color: InkColor;
    width: InkWidth;
    cloudy: boolean;
    onToggle?: () => void;
    onKind: (kind: ShapeToolKind) => void;
    onColor: (color: InkColor) => void;
    onWidth: (width: InkWidth) => void;
    onCloudy: (cloudy: boolean) => void;
  };
  /**
   * The stamps (B2-08): the menu has them; choosing one is to put it on a page. `active` is the
   * one chosen ("picture": one of the user's own). Without `onChoose` and `onPick` (the author
   * does not allow annotating) the menu is disabled.
   */
  stamp?: {
    active: StampName | SymbolKind | "picture" | null;
    onChoose?: (stamp: StampName) => void;
    onChooseSymbol?: (symbol: SymbolKind) => void;
    /** Asks for a picture of the user's own to make a stamp of. */
    onPick?: () => void;
    /** Opens the saved signatures dialog (B6-02). */
    onSignature?: () => void;
  };
  /**
   * The text box tool (B2-30): turned on or off with its button; a click on a page then asks what
   * the box says. Without a toggle (the author does not allow annotating) the button is disabled.
   */
  textBox?: { active: boolean; onToggle?: () => void };
  /**
   * The link tool (Issue #588, B6-03): turned on or off with its button; a click or drag on a page
   * then adds or edits a link. Without a toggle (the author does not allow annotating) the button is disabled.
   */
  link?: { active: boolean; onToggle?: () => void };
  /**
   * The security redaction tool (B2-21, ADR 0016): turned on or off with its button; a drag on a
   * page marks an area to be redacted. Without a toggle (the author forbids modifying or the
   * document is signed) the button is disabled and explains why.
   */
  redact?: { active: boolean; onToggle?: () => void; disabledReason?: string };
  /**
   * Turns the form of the open document into page content (B2-09); given only for a document
   * with a form. Without a click handler (the author does not allow filling in forms) the item
   * says so.
   */
  flatten?: { onClick?: () => void };
  /** Turns the annotations of the open document into page content (B12-01). */
  onFlattenAnnotations?: () => void;
  /** Why the annotations cannot be flattened: a signed document, or an author who forbids it. */
  flattenAnnotationsBlocked?: string;
  /** Resets every fillable form field back to its default value (B8-02, Issue #832). */
  onResetForm?: () => void;
  /** Why resetting the form cannot be used: no form, or the author forbids filling forms. */
  resetFormBlocked?: string;
  /** Exports listed non-password form field values as FDF, XFDF, XML, or CSV (B9-05, #905). */
  onExportFormData?: () => void;
  /** Why exporting form data cannot be used: no form, no exportable fields, or copying forbidden. */
  exportFormDataBlocked?: string;
  /** Fills in the form with the values of an FDF, XFDF, XML or CSV file (B9-05, #905). */
  onImportFormData?: () => void;
  /** Why form data cannot be imported: no form, or the author forbids filling in forms. */
  importFormDataBlocked?: string;
  /**
   * Recognises the text of the document's scanned pages now (B2-10); given only where the main
   * process can (not for demo data). `running` while it is doing so.
   */
  ocr?: { running: boolean; onStart: () => void };
  /** Saves a copy with invisible OCR text layers on scanned pages (B4-08, Issue #416). */
  onSearchableCopy?: () => void;
  /** Corrects OCR words in the page's invisible `3 Tr` text layer without altering visuals (B7-12, #749). */
  onCorrectRecognisedText?: () => void;
  /** Signed document or modify-disallowed document cannot correct recognised text: explains why. */
  correctRecognisedTextBlocked?: string;
  /**
   * "Edit text" (B7-13, #750): turned on or off; while it is on, a click on a line of a page
   * edits it in place. Given where the main process can, and the document may be changed.
   */
  onEditPageText?: () => void;
  /** Whether "edit text" is on. */
  editPageTextActive?: boolean;
  /** Why "edit text" cannot be used: a signed document, or one whose author forbids changes. */
  editPageTextBlocked?: string;
  /** Enters or leaves Form Edit Mode (B7-05, #687, ADR 0030). */
  onEditFormFields?: () => void;
  /** Whether Form Edit Mode is active. */
  editFormFieldsActive?: boolean;
  /** Why Form Edit Mode is disabled: missing permissions, signed document, or XFA form. */
  editFormFieldsBlocked?: string;
  /** The "⋯" menu opened. */
  onMoreMenuOpen?: () => void;
  /**
   * Whether the open document's file may be on the recent files list (#73): the menu offers
   * "不記錄此檔案". `recorded` is null until known.
   */
  recording?: { recorded: boolean | null; onChange: (record: boolean) => void };
  /**
   * The sensitive mark of the open document's file (B3-05): the menu offers to write it, or to
   * take it out when `marked`. Without it (demo data) the menu has no such item.
   */
  sensitive?: { marked: boolean; onClick: () => void };
  /** Central commands registry (B5-06, Ctrl+K). */
  commands?: Command[];
};

export function Toolbar(props: ToolbarProps) {
  const { document } = props;
  return (
    <header className="shrink-0">
      <div
        role="toolbar"
        aria-label={strings.appName}
        data-region="toolbar"
        className="flex min-h-12 shrink-0 flex-wrap items-center gap-1 border-b bg-background px-2 py-2"
      >
        <div data-toolbar-group="left" className="flex min-w-0 flex-wrap items-center gap-1">
          <IconButton label={t.toggleSidebar} shortcut="F4" pressed={props.sidebarOpen} onClick={props.onToggleSidebar}>
            {props.sidebarOpen ? <ChevronLeft /> : <PanelLeft />}
          </IconButton>
          <IconButton label={t.open} shortcut="Ctrl+O" onClick={props.onOpen}>
            <FolderOpen />
          </IconButton>

          {document && (
            <>
              <IconButton
                label={t.historyBack}
                shortcut="Alt+←"
                disabled={!props.canGoBack}
                onClick={props.onGoBack}
              >
                <ArrowLeft />
              </IconButton>
              <IconButton
                label={t.historyForward}
                shortcut="Alt+→"
                disabled={!props.canGoForward}
                onClick={props.onGoForward}
              >
                <ArrowRight />
              </IconButton>
              <PageInput
                key={`${document.currentPage}:${document.pageCount}:${document.pageLabels?.[document.currentPage - 1] ?? ""}`}
                pageCount={document.pageCount}
                currentPage={document.currentPage}
                pageLabels={document.pageLabels}
                inputRef={props.pageInputRef}
                onGoToPage={props.onGoToPage}
                onHint={props.onHint}
              />
              <div className="mx-1 h-6 w-px bg-border" aria-hidden />
              <IconButton label={t.zoomOut} shortcut="Ctrl+-" onClick={props.onZoomOut}>
                <Minus />
              </IconButton>
              <select
                aria-label={t.zoomLevel}
                className="h-8 rounded-md border bg-background px-2 text-sm"
                value={String(document.zoom)}
                onChange={(event) => {
                  const value = event.target.value;
                  props.onZoomChange(value === "fitWidth" || value === "fitPage" ? value : Number(value));
                }}
              >
                <option value="fitWidth">{t.fitWidth}</option>
                <option value="fitPage">{t.fitPage}</option>
                {typeof document.zoom === "number" && !ZOOM_LEVELS.includes(document.zoom) && (
                  <option value={document.zoom}>{t.zoomPercent(document.zoom)}</option>
                )}
                {ZOOM_LEVELS.map((level) => (
                  <option key={level} value={level}>
                    {t.zoomPercent(level)}
                  </option>
                ))}
              </select>
              <IconButton label={t.zoomIn} shortcut="Ctrl+=" onClick={props.onZoomIn}>
                <Plus />
              </IconButton>
              <div className="mx-1 h-6 w-px bg-border" aria-hidden />
              <IconButton label={t.rotateCcw} shortcut="Ctrl+[" onClick={() => props.onRotate(-1)}>
                <RotateCcw />
              </IconButton>
              <IconButton label={t.rotateCw} shortcut="Ctrl+]" onClick={() => props.onRotate(1)}>
                <RotateCw />
              </IconButton>
            </>
          )}
        </div>

        <div className="flex-1" />
        <div data-toolbar-group="right" className="flex min-w-0 flex-wrap items-center gap-1">
          {document && props.highlight && (
            <IconButton
              label={
                props.highlight.onClick
                  ? t.highlight(strings.annotations.colors[props.highlight.color])
                  : t.highlightNeedsText
              }
              disabled={!props.highlight.onClick}
              onClick={props.highlight.onClick}
            >
              <Highlighter />
            </IconButton>
          )}
          {document && props.underline && (
            <IconButton
              label={
                props.underline.onClick
                  ? t.underline(strings.annotations.colors[props.underline.color])
                  : t.underlineNeedsText
              }
              disabled={!props.underline.onClick}
              onClick={props.underline.onClick}
            >
              <Underline />
            </IconButton>
          )}
          {document && props.strikeOut && (
            <IconButton
              label={
                props.strikeOut.onClick
                  ? t.strikeOut(strings.annotations.colors[props.strikeOut.color])
                  : t.strikeOutNeedsText
              }
              disabled={!props.strikeOut.onClick}
              onClick={props.strikeOut.onClick}
            >
              <Strikethrough />
            </IconButton>
          )}
          {document && props.squiggly && (
            <IconButton
              label={
                props.squiggly.onClick
                  ? t.squiggly(strings.annotations.colors[props.squiggly.color])
                  : t.squigglyNeedsText
              }
              disabled={!props.squiggly.onClick}
              onClick={props.squiggly.onClick}
            >
              <LineSquiggle />
            </IconButton>
          )}
          {document && props.pen && <PenControls pen={props.pen} />}
          {document && props.shape && <ShapeControls shape={props.shape} />}
          {document && props.stamp && <StampMenu stamp={props.stamp} />}
          {document && props.textBox && (
            <IconButton
              label={strings.annotations.textBox}
              // The reason, when it is disabled, is in the tooltip.
              shortcut={props.textBox.onToggle ? undefined : strings.annotations.notAllowed}
              pressed={props.textBox.active}
              disabled={!props.textBox.onToggle}
              onClick={props.textBox.onToggle}
              data-text-box-button=""
            >
              <Type />
            </IconButton>
          )}
          {document && (props.onEditPageText || props.editPageTextBlocked) && (
            <IconButton
              label={strings.editText.tool}
              // The reason, when it is disabled, is in the tooltip.
              shortcut={props.editPageTextBlocked}
              pressed={props.editPageTextActive === true}
              disabled={!props.onEditPageText}
              onClick={props.onEditPageText}
              data-edit-text-button=""
            >
              <TextCursorInput />
            </IconButton>
          )}
          {document && props.link && (
            <IconButton
              label={strings.links.tool}
              shortcut={props.link.onToggle ? undefined : strings.annotations.notAllowed}
              pressed={props.link.active}
              disabled={!props.link.onToggle}
              onClick={props.link.onToggle}
              data-link-button=""
            >
              <Link2 />
            </IconButton>
          )}
          {document && props.redact && (
            <IconButton
              label={strings.redaction.tool}
              shortcut={props.redact.onToggle ? undefined : props.redact.disabledReason}
              pressed={props.redact.active}
              disabled={!props.redact.onToggle}
              onClick={props.redact.onToggle}
              data-redact-button=""
            >
              <Eraser />
            </IconButton>
          )}
          {document && props.onReadAloud && (
            <IconButton
              label={t.readAloud}
              shortcut="Ctrl+Shift+U"
              pressed={props.readAloudOpen}
              onClick={props.onReadAloud}
            >
              <Volume2 />
            </IconButton>
          )}
          {document && (
            <IconButton label={t.search} shortcut="Ctrl+F" pressed={props.searchOpen} onClick={props.onSearch}>
              <Search />
            </IconButton>
          )}
          <MoreMenu {...props} />
        </div>
      </div>
    </header>
  );
}

/** The pen's button, and next to it the menu of its color and thickness. */
function PenControls({ pen }: { pen: NonNullable<ToolbarProps["pen"]> }) {
  const labels = strings.annotations;
  return (
    <>
      <IconButton
        label={labels.pen}
        // The reason, when it is disabled, is in the tooltip.
        shortcut={pen.onToggle ? undefined : labels.notAllowed}
        pressed={pen.active}
        disabled={!pen.onToggle}
        onClick={pen.onToggle}
      >
        <Pencil />
      </IconButton>
      <DropdownMenu>
        <DropdownMenuTrigger render={<Button variant="ghost" size="icon-sm" aria-label={labels.penStyle} disabled={!pen.onToggle} />}>
          <ChevronDown />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-40">
          <DropdownMenuGroup>
            <DropdownMenuRadioGroup value={pen.color} onValueChange={(value) => pen.onColor(value as InkColor)}>
              {INK_COLORS.map((color) => (
                <DropdownMenuRadioItem key={color} value={color}>
                  <span
                    aria-hidden
                    className="mr-2 inline-block size-3 rounded-full border border-black/20"
                    style={{ backgroundColor: INK_SWATCH[color] }}
                  />
                  {labels.inkColors[color]}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuGroup>
          <DropdownMenuSeparator />
          <DropdownMenuGroup>
            <DropdownMenuRadioGroup value={pen.width} onValueChange={(value) => pen.onWidth(value as InkWidth)}>
              {INK_WIDTHS.map((width) => (
                <DropdownMenuRadioItem key={width} value={width}>
                  {labels.inkWidths[width]}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  );
}

const SHAPE_ICONS: Record<ShapeToolKind, typeof Square> = {
  rectangle: Square,
  ellipse: Circle,
  line: Minus,
  arrow: ArrowRight,
  polygon: Pentagon,
  polyLine: Waypoints,
};

/** The shape tool's button, and next to it the menu of shape kinds, colors, and line widths. */
function ShapeControls({ shape }: { shape: NonNullable<ToolbarProps["shape"]> }) {
  const labels = strings.annotations;
  const Icon = SHAPE_ICONS[shape.kind];
  return (
    <>
      <IconButton
        label={labels.shapeWithKind(labels.shape, labels.shapeKinds[shape.kind])}
        shortcut={shape.onToggle ? undefined : labels.notAllowed}
        pressed={shape.active}
        disabled={!shape.onToggle}
        onClick={shape.onToggle}
        data-shape-button=""
      >
        <Icon />
      </IconButton>
      <DropdownMenu>
        <DropdownMenuTrigger render={<Button variant="ghost" size="icon-sm" aria-label={labels.shapeStyle} disabled={!shape.onToggle} />}>
          <ChevronDown />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-44">
          <DropdownMenuGroup>
            <DropdownMenuLabel>{labels.shape}</DropdownMenuLabel>
            <DropdownMenuRadioGroup value={shape.kind} onValueChange={(value) => shape.onKind(value as ShapeToolKind)}>
              <DropdownMenuRadioItem value="rectangle">
                <Square className="mr-2 size-4" />
                {labels.shapeKinds.rectangle}
              </DropdownMenuRadioItem>
              <DropdownMenuRadioItem value="ellipse">
                <Circle className="mr-2 size-4" />
                {labels.shapeKinds.ellipse}
              </DropdownMenuRadioItem>
              <DropdownMenuRadioItem value="line">
                <Minus className="mr-2 size-4" />
                {labels.shapeKinds.line}
              </DropdownMenuRadioItem>
              <DropdownMenuRadioItem value="arrow">
                <ArrowRight className="mr-2 size-4" />
                {labels.shapeKinds.arrow}
              </DropdownMenuRadioItem>
              <DropdownMenuRadioItem value="polygon">
                <Pentagon className="mr-2 size-4" />
                {labels.shapeKinds.polygon}
              </DropdownMenuRadioItem>
              <DropdownMenuRadioItem value="polyLine">
                <Waypoints className="mr-2 size-4" />
                {labels.shapeKinds.polyLine}
              </DropdownMenuRadioItem>
            </DropdownMenuRadioGroup>
          </DropdownMenuGroup>
          {shapeSupportsCloudy(shape.kind) && (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuCheckboxItem
                checked={shape.cloudy}
                onCheckedChange={(checked) => shape.onCloudy(Boolean(checked))}
              >
                {labels.cloudy}
              </DropdownMenuCheckboxItem>
            </>
          )}
          <DropdownMenuSeparator />
          <DropdownMenuGroup>
            <DropdownMenuRadioGroup value={shape.color} onValueChange={(value) => shape.onColor(value as InkColor)}>
              {INK_COLORS.map((color) => (
                <DropdownMenuRadioItem key={color} value={color}>
                  <span
                    aria-hidden
                    className="mr-2 inline-block size-3 rounded-full border border-black/20"
                    style={{ backgroundColor: INK_SWATCH[color] }}
                  />
                  {labels.inkColors[color]}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuGroup>
          <DropdownMenuSeparator />
          <DropdownMenuGroup>
            <DropdownMenuRadioGroup value={shape.width} onValueChange={(value) => shape.onWidth(value as InkWidth)}>
              {INK_WIDTHS.map((width) => (
                <DropdownMenuRadioItem key={width} value={width}>
                  {labels.inkWidths[width]}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  );
}

/** The stamps: the menu of them, the one chosen marked. */
function StampMenu({ stamp }: { stamp: NonNullable<ToolbarProps["stamp"]> }) {
  const labels = strings.annotations;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button
            variant="ghost"
            size="icon"
            aria-label={labels.stamp}
            title={stamp.onChoose ? undefined : labels.notAllowed}
            disabled={!stamp.onChoose}
            data-stamp-button=""
            data-active={stamp.active !== null || undefined}
            className="data-active:bg-accent"
          />
        }
      >
        <Stamp />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-40">
        <DropdownMenuGroup>
          <DropdownMenuLabel>{labels.stamp}</DropdownMenuLabel>
          {/* Items, not a radio group: a choice closes the menu, and the pointer is the page's. */}
          {STAMPS.map((name) => (
            <DropdownMenuItem key={name} aria-current={stamp.active === name || undefined} onClick={() => stamp.onChoose?.(name)}>
              {labels.stamps[name]}
            </DropdownMenuItem>
          ))}
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuGroup>
          <DropdownMenuLabel>{labels.symbolGroup}</DropdownMenuLabel>
          {SYMBOLS.map((symbol) => {
            const Icon = symbol === "check" ? Check : symbol === "cross" ? X : Circle;
            return (
              <DropdownMenuItem
                key={symbol}
                aria-current={stamp.active === symbol || undefined}
                onClick={() => stamp.onChooseSymbol?.(symbol)}
              >
                <Icon aria-hidden className={symbol === "dot" ? "mr-2 size-3.5 fill-current" : "mr-2 size-4"} />
                {labels.symbols[symbol]}
              </DropdownMenuItem>
            );
          })}
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem
          aria-current={stamp.active === "picture" || undefined}
          disabled={!stamp.onPick}
          onClick={stamp.onPick}
        >
          {labels.pickPicture}
        </DropdownMenuItem>
        <DropdownMenuItem
          disabled={!stamp.onSignature}
          onClick={stamp.onSignature}
        >
          {labels.signature}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function PageInput({
  pageCount,
  currentPage,
  pageLabels,
  inputRef,
  onGoToPage,
  onHint,
}: {
  pageCount: number;
  currentPage: number;
  pageLabels?: string[];
  inputRef?: Ref<HTMLInputElement>;
  onGoToPage: (page: number) => void;
  onHint?: (text: string) => void;
}) {
  const currentLabel = pageLabels?.[currentPage - 1];
  const hasCustomLabel = currentLabel !== undefined && currentLabel !== String(currentPage);

  // Remounted (via key) whenever the current page changes, so the draft starts fresh.
  const [draft, setDraft] = useState(hasCustomLabel ? currentLabel : String(currentPage));
  const [invalid, setInvalid] = useState(false);
  // Unique per tab (MVP-14): every tab has a toolbar.
  const errorId = useId();

  return (
    <div className="relative flex items-center gap-1 text-sm">
      <input
        ref={inputRef}
        aria-label={hasCustomLabel ? t.pageNumberWithLabel(currentLabel, currentPage, pageCount) : t.pageNumber}
        aria-invalid={invalid}
        aria-describedby={invalid ? errorId : undefined}
        inputMode={pageLabels && pageLabels.length > 0 ? "text" : "numeric"}
        className="h-8 min-w-12 max-w-28 rounded-md border bg-background px-1 text-center aria-invalid:border-destructive"
        style={{ width: `${Math.max(3, draft.length + 1)}ch` }}
        value={draft}
        onChange={(event) => {
          setDraft(event.target.value);
          setInvalid(false);
        }}
        onFocus={(event) => event.target.select()}
        onKeyDown={(event) => {
          if (event.key !== "Enter") return;
          const raw = draft.trim();
          if (pageLabels && pageLabels.length > 0) {
            const matches: number[] = [];
            for (let i = 0; i < pageLabels.length; i++) {
              if (pageLabels[i] === raw) {
                matches.push(i + 1);
              }
            }
            if (matches.length > 0) {
              const targetPage = matches[0]!;
              if (matches.length > 1) {
                onHint?.(t.duplicatePageLabel(raw, targetPage));
              }
              onGoToPage(targetPage);
              return;
            }
          }
          const page = Number(raw);
          if (Number.isInteger(page) && page >= 1 && page <= pageCount) {
            onGoToPage(page);
          } else {
            setInvalid(true);
          }
        }}
      />
      <span className="text-muted-foreground">
        {hasCustomLabel ? t.pageCountWithLabel(currentPage, pageCount) : t.pageCount(pageCount)}
      </span>
      {invalid && (
        <span
          id={errorId}
          role="alert"
          className="absolute top-9 left-0 z-10 rounded-md border bg-popover px-2 py-1 whitespace-nowrap text-destructive shadow"
        >
          {t.pageOutOfRange(pageCount)}
        </span>
      )}
    </div>
  );
}

function MoreMenu(props: ToolbarProps) {
  const menu = strings.menu;
  const commands = props.commands ?? createCommands(props);
  const byId = new Map(commands.map((c) => [c.id, c]));

  const renderItem = (id: CommandId) => {
    const cmd = byId.get(id);
    if (!cmd || cmd.visibleInMenu === false) return null;
    return (
      <DropdownMenuItem
        key={cmd.id}
        disabled={cmd.menuDisabled ?? !cmd.enabled}
        onClick={cmd.run}
      >
        {cmd.menuLabel ?? cmd.name}
        {cmd.shortcutBadge && <DropdownMenuShortcut>{cmd.shortcutBadge}</DropdownMenuShortcut>}
      </DropdownMenuItem>
    );
  };

  return (
    <DropdownMenu onOpenChange={(open) => open && props.onMoreMenuOpen?.()}>
      <DropdownMenuTrigger render={<Button variant="ghost" size="icon" aria-label={t.more} />}>
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-56">
        {(props.onLayoutModeChange || props.onContinuousChange) && (
          <>
            <DropdownMenuGroup>
              <DropdownMenuLabel>{menu.pageLayout}</DropdownMenuLabel>
              {props.onLayoutModeChange && (
                <DropdownMenuRadioGroup
                  value={props.layoutMode ?? "single"}
                  onValueChange={(value) => props.onLayoutModeChange?.(value as PageLayoutMode)}
                >
                  <DropdownMenuRadioItem value="single">{byId.get("layoutSingle")?.name ?? menu.layoutSingle}</DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="twoPage">{byId.get("layoutTwoPage")?.name ?? menu.layoutTwoPage}</DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="twoPageCover">{byId.get("layoutTwoPageCover")?.name ?? menu.layoutTwoPageCover}</DropdownMenuRadioItem>
                </DropdownMenuRadioGroup>
              )}
              {props.onContinuousChange && (
                <DropdownMenuCheckboxItem
                  checked={props.continuous ?? true}
                  onCheckedChange={(checked) => props.onContinuousChange?.(Boolean(checked))}
                >
                  {byId.get("continuousScrolling")?.name ?? menu.continuousScrolling}
                </DropdownMenuCheckboxItem>
              )}
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
          </>
        )}
        <DropdownMenuGroup>
          <DropdownMenuLabel>{menu.appearance}</DropdownMenuLabel>
          <DropdownMenuRadioGroup
            value={props.theme}
            onValueChange={(value) => props.onThemeChange(value as ThemePreference)}
          >
            <DropdownMenuRadioItem value="system">{byId.get("themeSystem")?.name ?? menu.themeSystem}</DropdownMenuRadioItem>
            <DropdownMenuRadioItem value="light">{byId.get("themeLight")?.name ?? menu.themeLight}</DropdownMenuRadioItem>
            <DropdownMenuRadioItem value="dark">{byId.get("themeDark")?.name ?? menu.themeDark}</DropdownMenuRadioItem>
          </DropdownMenuRadioGroup>
          {props.onToggleFullscreen && (
            <DropdownMenuCheckboxItem
              checked={props.fullscreen ?? false}
              onCheckedChange={props.onToggleFullscreen}
            >
              {byId.get("fullscreen")?.name ?? menu.fullscreen}
              <DropdownMenuShortcut>{byId.get("fullscreen")?.shortcutBadge ?? "F11"}</DropdownMenuShortcut>
            </DropdownMenuCheckboxItem>
          )}
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        {renderItem("undo")}
        {renderItem("redo")}
        <DropdownMenuSeparator />
        {renderItem("save")}
        {renderItem("saveAs")}
        {renderItem("createPdf")}
        {renderItem("scanCreatePdf")}
        {renderItem("mergePdfs")}
        {props.ocr && renderItem("ocr")}
        {renderItem("searchableCopy")}
        {renderItem("correctRecognisedText")}
        {renderItem("editPageText")}
        {renderItem("editFormFields")}
        {props.flatten && renderItem("flatten")}
        {renderItem("flattenAnnotations")}
        {renderItem("resetForm")}
        {renderItem("exportFormData")}
        {renderItem("importFormData")}
        {renderItem("export")}
        {renderItem("exportAnnotations")}
        {renderItem("exportXfdf")}
        {renderItem("importXfdf")}
        {renderItem("compareText")}
        {renderItem("compareVisual")}
        {renderItem("privacyExport")}
        {renderItem("sanitizeCopy")}
        {renderItem("pageMarks")}
        {renderItem("watermark")}
        {renderItem("encryptCopy")}
        {renderItem("decryptCopy")}
        {renderItem("searchAll")}
        {renderItem("batch")}
        {props.onForgetPassword && renderItem("forgetPassword")}
        {renderItem("compressImages")}
        {renderItem("sign")}
        {renderItem("print")}
        {renderItem("documentProperties")}
        {renderItem("accessibilityCheck")}
        {props.sensitive && renderItem("sensitive")}
        {props.recording && (
          <DropdownMenuCheckboxItem
            checked={props.recording.recorded === false}
            disabled={props.recording.recorded === null}
            onCheckedChange={(checked) => props.recording?.onChange(!checked)}
          >
            {byId.get("dontRecord")?.name ?? menu.dontRecord}
          </DropdownMenuCheckboxItem>
        )}
        {renderItem("shortcuts")}
        {props.onShowSettings && renderItem("settings")}
        {renderItem("about")}
        <DropdownMenuSeparator />
        {renderItem("setDefault")}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
