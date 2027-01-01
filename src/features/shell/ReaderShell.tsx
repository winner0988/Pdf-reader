import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";

import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { TooltipProvider } from "@/components/ui/tooltip";
import { HIGHLIGHT_COLORS, SWATCH } from "@/features/annotations/model";
import type { SignaturesApi } from "@/features/annotations/signaturesApi";
import { SignaturesDialog } from "@/features/annotations/SignaturesDialog";
import { NoteDialog } from "@/features/annotations/NoteDialog";
import type { InlineTextEditorHandle } from "@/features/annotations/InlineTextEditor";
import type { InlineTextBoxSession } from "@/features/annotations/PageAnnotations";
import { createAnnotationSource, type AnnotationsApi } from "@/features/annotations/source";
import { pictureRectAt, redactionRectAt, stampRectAt, symbolRectAt, linkRectAt, type ShapeToolKind, type Tool } from "@/features/annotations/tools";
import { useAnnotations } from "@/features/annotations/useAnnotations";
import { RedactionConfirmDialog } from "@/features/redaction/RedactionConfirmDialog";
import { FindPersonalDataDialog } from "@/features/redaction/FindPersonalDataDialog";
import { rectOfQuad, type RedactionMarkItem } from "@/features/redaction/model";
import { DetectedFieldsPanel } from "@/features/forms/DetectedFields";
import { FieldEdits, until } from "@/features/forms/edits";
import { addFieldsEdit, useFieldDetection } from "@/features/forms/fieldDetection";
import { FieldPropertiesPanel, type FormInspectorTab } from "@/features/forms/FieldPropertiesPanel";
import { FlattenDialog } from "@/features/forms/FlattenDialog";
import { FormEditBlockedDialog } from "@/features/forms/FormEditBlockedDialog";
import { FormScriptsBar } from "@/features/forms/FormScriptsBar";
import { useFormScripts } from "@/features/forms/useFormScripts";
import {
  defaultFieldRectAt,
  defaultNewFieldProperties,
  NEW_FIELD_KINDS,
  nextRadioButtonRect,
} from "@/features/forms/formEditModel";
import type { FormEditSession } from "@/features/forms/PageEditableFields";
import {
  ImportFormDataDialog,
  type VisibleFormDataImportOutcome,
} from "@/features/forms/ImportFormDataDialog";
import { ResetFormDialog } from "@/features/forms/ResetFormDialog";
import { createFormSource, type FormsApi } from "@/features/forms/source";
import { BlockedLinkDialog, LinkConfirmDialog } from "@/features/links/LinkDialogs";
import { LinkEditDialog } from "@/features/links/LinkEditDialog";
import type { OcrApi } from "@/features/ocr/api";
import type { OcrTab } from "@/features/ocr/model";
import { SearchableCopyDialog } from "@/features/ocr/SearchableCopyDialog";
import { useOcrView } from "@/features/ocr/useOcrView";
import type { CreateApi } from "@/features/create/api";
import { CreatePdfDialog } from "@/features/create/CreatePdfDialog";
import type { ScanApi } from "@/features/scan/api";
import { ScanDialog } from "@/features/scan/ScanDialog";
import type { MergeApi } from "@/features/merge/api";
import { MergePdfsDialog } from "@/features/merge/MergePdfsDialog";
import { fitsClipboard, type SensitiveApi } from "@/features/sensitive/api";
import { SensitiveDialog } from "@/features/sensitive/SensitiveDialog";
import type { SigningApi } from "@/features/signing/api";
import { SignDialog } from "@/features/signing/SignDialog";
import type { ExportApi } from "@/features/export/api";
import { AnnotationSummaryDialog } from "@/features/export/AnnotationSummaryDialog";
import { ImportXfdfDialog, type VisibleXfdfImportOutcome } from "@/features/annotations/ImportXfdfDialog";
import { CompareDialog, type CompareTabOption } from "@/features/compare/CompareDialog";
import { VisualCompareDialog } from "@/features/compare/VisualCompareDialog";
import type { CompareApi } from "@/features/compare/api";
import { ExportDialog } from "@/features/export/ExportDialog";
import { CompressDialog } from "@/features/saving/CompressDialog";
import { useOpenBatch } from "@/features/batch/useOpenBatch";
import { DecryptDialog } from "@/features/saving/DecryptDialog";
import { EncryptDialog } from "@/features/saving/EncryptDialog";
import { PageMarksDialog } from "@/features/saving/PageMarksDialog";
import { DocumentWatermarkDialog } from "@/features/batch/DocumentWatermarkDialog";
import { PrivacyExportDialog } from "@/features/saving/PrivacyExportDialog";
import { SanitizeDialog } from "@/features/saving/SanitizeDialog";
import { createLinkSource, type LinksApi } from "@/features/links/source";
import { ALL_PERMISSIONS, restrictionSummary } from "@/features/permissions/permissions";
import type { SpeechApi } from "@/features/readAloud/api";
import { ReadAloudBar } from "@/features/readAloud/ReadAloudBar";
import { useReadAloud } from "@/features/readAloud/useReadAloud";
import type { RecentApi } from "@/features/recent/api";
import type { UpdatesApi } from "@/features/settings/updates";
import type { SavingApi } from "@/features/saving/api";
import { saveAsHelps } from "@/features/saving/messages";
import { SaveFailedDialog } from "@/features/saving/SaveFailedDialog";
import { useSearch, type SearchApi } from "@/features/search/useSearch";
import type { FontsApi } from "@/features/settings/FontsSection";
import type { PasswordsApi } from "@/features/settings/PasswordsSection";
import { SettingsDialog } from "@/features/settings/SettingsDialog";
import { useTextIndex } from "@/features/textIndex/useTextIndex";
import { useSettings } from "@/features/settings/useSettings";
import { RecalledBanner } from "@/features/passwords/RecalledBanner";
import { RecoveryBanner } from "@/features/recovery/RecoveryBanner";
import { LayersBanner } from "@/features/layers/LayersBanner";
import type { LayersApi } from "@/features/layers/api";
import { useLayers } from "@/features/layers/useLayers";
import { SecurityBanner } from "@/features/security-banner/SecurityBanner";
import { SecurityDetails } from "@/features/security-banner/SecurityDetails";
import { SignatureBanner } from "@/features/signatures/SignatureBanner";
import { SignatureDetails } from "@/features/signatures/SignatureDetails";
import type { SignatureView } from "@/features/signatures/useSignatures";
import { hasBannerContent } from "@/features/security-banner/summary";
import { AboutDialog, SetDefaultFailedDialog, ShortcutsDialog } from "@/features/shell/dialogs";
import { CommandPalette } from "@/features/commands/CommandPalette";
import { createCommands } from "@/features/commands/registry";
import type { CommandOptions } from "@/features/commands/types";
import { APP_VERSION } from "@/features/shell/version";
import { rotate, sameSession, stepZoom, type Rotation, type ShellState, type Zoom } from "@/features/shell/model";
import { DocumentPropertiesDialog } from "@/features/properties/DocumentPropertiesDialog";
import type { PropertiesApi } from "@/features/properties/api";
import { AccessibilityCheckDialog } from "@/features/accessibility/AccessibilityCheckDialog";
import type { AccessibilityCheckApi } from "@/features/accessibility/api";
import { PrintDialog, type PrintJob } from "@/features/print/PrintDialog";
import { PrintPages } from "@/features/print/PrintPages";
import { freePrintPages, LOW_RES_PRINT_DPI, PRINT_DPI, renderForPrint } from "@/features/print/render";
import { SearchBar } from "@/features/shell/SearchBar";
import { Sidebar, type SidebarTab } from "@/features/shell/Sidebar";
import { EmptyState, ErrorState, LoadingState, PasswordState } from "@/features/shell/states";
import { StatusBar } from "@/features/shell/StatusBar";
import { Toolbar } from "@/features/shell/Toolbar";
import { useShortcuts } from "@/features/shortcuts/useShortcuts";
import type { SystemApi } from "@/features/system/defaultApp";
import { createTextSource, type TextApi } from "@/features/text/source";
import type { EditableLinesSession, EditingLine } from "@/features/editText/PageEditableLines";
import type { EditingApi } from "@/features/thumbnails/api";
import type { PageEditing, SavePages } from "@/features/thumbnails/Thumbnails";
import { ReplacePagesDialog } from "@/features/thumbnails/ReplacePagesDialog";
import { SourceLayersDialog } from "@/features/thumbnails/SourceLayersDialog";
import { SourcePasswordDialog } from "@/features/thumbnails/SourcePasswordDialog";
import { UndoPasswordDialog } from "@/features/thumbnails/UndoPasswordDialog";
import { useTheme } from "@/features/theme/useTheme";
import { DocumentView, type DocumentViewHandle, type RecognisedWordsSession } from "@/features/viewer/DocumentView";
import type { PageLayoutMode } from "@/features/viewer/layout";
import { PresentationMode } from "@/features/viewer/PresentationMode";
import { tauriWindowApi, type WindowApi } from "@/features/window/api";
import {
  adjustHistoryForEdit,
  canGoBack,
  canGoForward,
  clampHistoryToPageCount,
  createNavigationHistory,
  historyGoBack,
  historyGoForward,
  recordNavigation,
  type NavigationLocation,
} from "@/features/viewer/history";
import { errorCodeOf, type PageRenderer, type RenderApi } from "@/features/viewer/renderer";
import type { OutlineView } from "@/features/outline/tree";
import { strings } from "@/i18n";
import type {
  AnnotationId,
  BlockedAction,
  CaptureProtection,
  InkColor,
  InkWidth,
  DocumentId,
  Edit,
  EditableFormField,
  EditableLine,
  EditableLineRefusal,
  EditableLinesPage,
  FieldId,
  FieldPropertiesPatch,
  FontId,
  FormEditUnusable,
  LinkPreview,
  LinkTarget,
  NewFieldKind,
  NewLinkTarget,
  PageFieldProperties,
  PageLink,
  PagesSource,
  PersonalDataMatch,
  RecognisedWord,
  RecognisedWordsPage,
  Rect,
  RedactionSummary,
  SaveResult,
  StampName,
  SymbolKind,
  TextBoxModelId,
} from "@/ipc/generated/contract";
import { LIMITS } from "@/ipc/generated/contract";

/**
 * A link dialog that is open: the confirmation of a web link (with how to open it: by the
 * page link's or outline item's id, never by URI), or why a link is blocked.
 */
type LinkDialog =
  | { kind: "confirm"; key: string; preview: LinkPreview; open: () => Promise<void> }
  | { kind: "blocked"; action: BlockedAction; content: string | null };

type ReaderShellProps = {
  state: ShellState;
  onOpen: () => void;
  onClose?: () => void;
  onRetry?: () => void;
  /** The password the user typed for an encrypted document (MVP-16), and whether to remember it (B2-26). */
  onUnlock?: (password: string, remember: boolean) => void;
  /** Forgets the password the app remembers for this tab's file (B2-26). */
  onForgetPassword?: () => void;
  /** The passwords the app remembers, in the settings (B2-26); without it (demo data, tests) they are not shown. */
  passwordsApi?: PasswordsApi;
  /** Files are being dragged over the window: the canvas shows it is a drop target. */
  dropActive?: boolean;
  /** Renders pages; without it (demo data, tests) pages are placeholders. */
  renderer?: PageRenderer;
  renderApi?: RenderApi;
  /** The open document's outline (loaded separately so loading it does not reset the view). */
  outline?: OutlineView;
  /** Searches the open document; without it (demo data, tests) the search bar finds nothing. */
  searchApi?: SearchApi;
  /** The pages' links; without it (demo data, tests) pages have none. */
  linksApi?: LinksApi;
  /** The pages' text for selecting and copying; without it (demo data, tests) none can be selected. */
  textApi?: TextApi;
  /** The pages' annotations (B2-07); without it (demo data, tests) pages have none to show. */
  annotationsApi?: AnnotationsApi;
  /** The pages' form fields (B2-09); without it (demo data, tests) pages have none to show. */
  formsApi?: FormsApi;
  /** The document's digital signatures, verified (B2-14); without it (demo data, tests) it has none to show. */
  signatures?: SignatureView;
  /** Opens Windows Settings for "set as default"; without it (demo data, tests) nothing happens. */
  systemApi?: SystemApi;
  /** The recently opened files (#73); without it (demo data, tests) the start screen lists none. */
  recentApi?: RecentApi;
  /** Exports pages as text or PNG files (B2-04); without it (demo data, tests) nothing can be. */
  exportApi?: ExportApi;
  /** Compares text with another open tab (B3-24, E9); without it the menu item is disabled. */
  compareApi?: CompareApi;
  /** Other open tabs available for comparison. */
  otherTabs?: CompareTabOption[];
  /** Saves the document (B2-02); without it (demo data, tests) nothing can be. */
  savingApi?: SavingApi;
  /** Does one thing to many files (B3-04); without it (demo data, tests) nothing can be. */
  /** Makes a PDF of files (B3-03); without it (demo data, tests) nothing can be. */
  createApi?: CreateApi;
  /** Creates a PDF from a WIA scanner (B7-07, #689); without it (demo data, tests) not offered. */
  scanApi?: ScanApi;
  /** Merges multiple PDFs into a new file with bookmarks (B5-03, #440); without it, not offered. */
  mergeApi?: MergeApi;
  /** Optional app-level callback when sensitive-mark verification fails after a merge. */
  onMergeSensitiveFailed?: (message: string) => void;
  /**
   * Sensitive documents (B3-05): the mark in the file, the settings' list, and the clipboard that
   * keeps their copied text out of Windows' clipboard history. Without it (demo data, tests) there
   * is no mark to write, and text is copied as from any document.
   */
  sensitiveApi?: SensitiveApi;
  /** Signing the document into a copy (B3-06); without it the menu item is disabled. */
  signingApi?: SigningApi;
  /** Page management in the thumbnails (B2-05); without it (demo data, tests) pages stay as they are. */
  editingApi?: EditingApi;
  /** The update check in the settings (#64); without it (demo data, tests) it is not offered. */
  updatesApi?: UpdatesApi;
  /** Custom imported fonts for text boxes (B2-32); without it (demo data, tests) they are not offered. */
  fontsApi?: FontsApi;
  /** Recognising the text of scanned pages (B2-10); without it (demo data, tests) it is not offered. */
  ocrApi?: OcrApi;
  /** Saved signature images (B6-02); without it (demo data, tests) they cannot be placed or managed. */
  signaturesApi?: SignaturesApi;
  /** How it goes for this tab's document: the latest progress, and which pages' text is new. */
  ocr?: OcrTab;
  /**
   * The document of the tab as the main process last said it, which can be a moment ahead of the
   * state shown: the next field of a form, saving and closing must not use the document this
   * page was still showing (B2-09). Without it (demo data, tests) the document shown is the latest.
   */
  latest?: () => { doc: DocumentId; unsaved: boolean } | undefined;
  /** The values of the form on their way to the document (B2-09); shared, so that closing a tab can wait for them. */
  fieldEdits?: FieldEdits;
  /** Whether this shell is the one shown (MVP-14): a hidden tab shell handles no keys. */
  active?: boolean;
  /** Whether the window is kept out of screen captures (B3-13): for the status bar. */
  captureProtection?: CaptureProtection;
  /**
   * A page (1-based) to show once the document is open: a result of the search of every
   * document (B3-21) was opened in this tab. `onJumped` says it was shown.
   */
  jumpToPage?: number;
  onJumped?: () => void;
  /** Full-screen window commands (B4-03). */
  windowApi?: WindowApi;
  /** Delay before the loading state appears; tests pass 0. */
  loadingDelayMs?: number;
  /** Document properties and font discovery (B5-04). */
  propertiesApi?: PropertiesApi;
  /** Read-only PDF accessibility check (B8-04, #834). */
  accessibilityCheckApi?: AccessibilityCheckApi;
  /** Document layers listing and view-only toggling (B5-05, #442). */
  layersApi?: LayersApi;
  /** Read-aloud offline Windows speech API (B6-14, #599); without it (demo data, tests) the button is hidden. */
  speechApi?: SpeechApi;
};

/** Below this width the sidebar floats over the canvas (docs/ux/screen-map.md, section 1). */
const OVERLAY_SIDEBAR_BELOW_PX = 960;

const isNarrowWindow = () => window.innerWidth < OVERLAY_SIDEBAR_BELOW_PX;

/** How long the status bar shows a hint, such as that a page has no text to select. */
const HINT_MS = 4000;

/** A search is done again this long after the last page whose text was recognised (B2-10). */
const SEARCH_REFRESH_MS = 1000;

/** Text the WebView itself has selected (in a dialog, say): Ctrl+C copies that, not the PDF's. */
const hasPageSelection = () => (window.getSelection()?.toString() ?? "") !== "";

/** Region order for F6 / Shift+F6 (docs/ux/screen-map.md, section 7). */
const REGION_ORDER = ["toolbar", "banner", "form-scripts", "sidebar", "canvas"];

/** Moves focus to the next or previous region of `shell`: every tab has its own regions (MVP-14). */
function focusRegion(shell: HTMLElement | null, direction: 1 | -1) {
  if (!shell) return;
  const regions = REGION_ORDER.map((name) =>
    shell.querySelector<HTMLElement>(`[data-region="${name}"]`),
  ).filter((element): element is HTMLElement => element !== null);
  if (regions.length === 0) return;
  const current = regions.findIndex((region) => region.contains(document.activeElement));
  const next = regions[(current + direction + regions.length) % regions.length]!;
  const focusable = next.querySelector<HTMLElement>(
    "button:not([disabled]), input, select, [tabindex]:not([tabindex='-1'])",
  );
  (focusable ?? next).focus();
}

export function ReaderShell({
  state,
  onOpen,
  onClose,
  onRetry,
  onUnlock,
  onForgetPassword,
  passwordsApi,
  dropActive = false,
  renderer,
  renderApi,
  outline,
  searchApi,
  linksApi,
  textApi,
  annotationsApi,
  formsApi,
  signatures,
  systemApi,
  recentApi,
  exportApi,
  compareApi,
  otherTabs,
  savingApi,
  createApi,
  scanApi,
  mergeApi,
  onMergeSensitiveFailed,
  sensitiveApi,
  signingApi,
  editingApi,
  updatesApi,
  fontsApi,
  signaturesApi,
  ocrApi,
  ocr,
  latest,
  fieldEdits,
  active = true,
  captureProtection,
  jumpToPage,
  onJumped,
  loadingDelayMs,
  windowApi = tauriWindowApi,
  propertiesApi,
  accessibilityCheckApi,
  layersApi,
  speechApi,
}: ReaderShellProps) {
  const [theme, setTheme] = useTheme();
  const [sidebarOpen, setSidebarOpen] = useState(() => !isNarrowWindow());
  const [sidebarTab, setSidebarTab] = useState<SidebarTab>("outline");
  const [layersBannerDismissed, setLayersBannerDismissed] = useState(false);
  const [layerRevision, setLayerRevision] = useState(0);
  const [fullscreen, setFullscreen] = useState(false);
  /**
   * The window's full-screen requests (B4-03): what was asked for last, the number of the last
   * request and of the last one settled, the window's last answer, and the chain that sends them
   * one at a time. `wanted` is ahead of `fullscreen` while an answer is on its way, so a second
   * F11 pressed before the first one's answer asks to leave full screen instead of asking to
   * enter it again (#899).
   */
  const fullscreenRequests = useRef({
    wanted: false,
    latest: 0,
    settled: 0,
    answered: false,
    queue: Promise.resolve(),
  });
  const [presentation, setPresentation] = useState<{ page: number } | null>(null);
  const wasAlreadyFullscreen = useRef(false);
  const originalPageBeforePresentation = useRef(1);
  const [searchOpen, setSearchOpen] = useState(false);
  /**
   * What the banner said each time the user closed it: it comes back only with something it did
   * not say then, as when the pages of a file with other content come in (B2-06).
   */
  const [bannerDismissed, setBannerDismissed] = useState<string[]>([]);
  /** The user left the changes an earlier run left for later (B2-13): offered again next time. */
  const [recoveryDismissed, setRecoveryDismissed] = useState(false);
  const [recoveryBusy, setRecoveryBusy] = useState(false);
  /** The notice that the file opened with a remembered password was closed (B2-26). */
  const [recalledDismissed, setRecalledDismissed] = useState(false);
  /** "Remember" is ticked in the password form: kept across a wrong password, off for every other file. */
  const [rememberPassword, setRememberPassword] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  /** The signatures' banner was closed, and their panel is open (B2-14). */
  const [signaturesDismissed, setSignaturesDismissed] = useState(false);
  const [signaturesOpen, setSignaturesOpen] = useState(false);
  /** What the link under the pointer does (status bar). */
  const [linkHover, setLinkHover] = useState<string | null>(null);
  const [linkDialog, setLinkDialog] = useState<LinkDialog | null>(null);
  /** Whether any of the document's text is selected (MVP-15). */
  const [textSelected, setTextSelected] = useState(false);
  const [linkEditDialogState, setLinkEditDialogState] = useState<
    | { mode: "add"; page: number; rect: Rect }
    | { mode: "edit"; link: PageLink }
    | null
  >(null);
  const [linkEditDialogSession, setLinkEditDialogSession] = useState<{
    state: typeof linkEditDialogState;
    id: number;
  }>({ state: null, id: 0 });
  if (linkEditDialogSession.state !== linkEditDialogState) {
    setLinkEditDialogSession({
      state: linkEditDialogState,
      id: linkEditDialogSession.id + 1,
    });
  }
  const linkEditDialogRef = useRef(linkEditDialogState);
  const linkEditCancelledRef = useRef<object | null>(null);
  /** A passing message in the status bar; `id` counts them, so the same one shows anew each time. */
  const [hint, setHint] = useState<{ text: string; id: number; done: boolean } | null>(null);
  const [mergeErrorNotice, setMergeErrorNotice] = useState<string | null>(null);
  const [zoom, setZoom] = useState<Zoom>("fitWidth");
  const [layoutMode, setLayoutMode] = useState<PageLayoutMode>("single");
  const [continuous, setContinuous] = useState(true);
  /** What a fit mode currently shows, so zoom steps continue from there. */
  const [fitPercent, setFitPercent] = useState(100);
  const [rotation, setRotation] = useState<Rotation>(0);
  const [currentPage, setCurrentPage] = useState(1);
  const [navHistory, setNavHistory] = useState(createNavigationHistory);
  // The batch dialog is the app's (BatchHost): a batch outlives this screen.
  const openBatch = useOpenBatch();
  // So is the search of every document (B3-21): what it opens is a new tab.
  const textIndex = useTextIndex();
  const settingsNow = useSettings()?.settings;
  const textIndexOn = settingsNow !== undefined && settingsNow.textIndex && settingsNow.recordRecentFiles;
  const [dialog, setDialog] = useState<
| "shortcuts"
    | "about"
    | "settings"
    | "setDefaultFailed"
    | "print"
    | "export"
    | "exportAnnotations"
    | "compare"
    | "compareVisual"
    | "privacyExport"
    | "sanitize"
    | "pageMarks"
    | "watermark"
    | "encrypt"
    | "decrypt"
    | "compress"
    | "searchableCopy"
    | "create"
    | "scan"
    | "merge"
    | "sensitive"
    | "sign"
    | "signatures"
    | "commandPalette"
    | "properties"
    | "accessibilityCheck"
    | null
  >(
    null,
  );
  /** Why saving failed (B2-02), while that is shown. */
  const [saveFailed, setSaveFailed] = useState<unknown>(null);
  /** Pages rendered for printing, while the system's print dialog is up (MVP-17). */
  const [printJob, setPrintJob] = useState<PrintJob | null>(null);
  /** What the pointer does on the pages (B2-08): draws with the pen, or puts a stamp down. */
  const [tool, setTool] = useState<Tool | null>(null);
  /** Whether the user is in `3 Tr` recognised-text correction mode (B7-12, #749). */
  const [correctRecognisedTextMode, setCorrectRecognisedTextMode] = useState(false);
  const [editingRecognisedWord, setEditingRecognisedWord] = useState<{ page: number; wordId: number } | null>(null);
  const [recognisedPageStatus, setRecognisedPageStatus] = useState<{
    doc: DocumentId;
    statuses: ReadonlyMap<number, RecognisedWordsPage | null>;
  } | null>(null);
  /** Whether "edit text" is on (B7-13, #750): a click on a line of a page edits it. */
  const [editTextMode, setEditTextMode] = useState(false);
  const [editingLine, setEditingLine] = useState<EditingLine | null>(null);
  const [editableLinesStatus, setEditableLinesStatus] = useState<{
    doc: DocumentId;
    statuses: ReadonlyMap<number, EditableLinesPage | null>;
  } | null>(null);
  /** Whether the document's file may be on the recent files list (#73); null until asked. */
  const [recorded, setRecorded] = useState<boolean | null>(null);
  /** Security redaction (B2-21, ADR 0016). */
  const [redactionSummary, setRedactionSummary] = useState<RedactionSummary | null>(null);
  const [redactionMarks, setRedactionMarks] = useState<RedactionMarkItem[]>([]);
  const [redactionConfirmOpen, setRedactionConfirmOpen] = useState(false);
  const [findPersonalDataOpen, setFindPersonalDataOpen] = useState(false);
  const [flattenOpen, setFlattenOpen] = useState(false);
  const [resetFormTarget, setResetFormTarget] = useState<{ count: number; hasDocumentFields: boolean } | null>(null);
  /** Form Edit Mode (B7-05, #687, ADR 0030): create, move, resize, delete fields & reorder Tab order. */
  const [formEditMode, setFormEditMode] = useState(false);
  const [formPlacingKind, setFormPlacingKind] = useState<NewFieldKind | null>(null);
  const [selectedFormField, setSelectedFormField] = useState<{ page: number; id: FieldId } | null>(null);
  const [formInspectorTab, setFormInspectorTab] = useState<FormInspectorTab>("properties");
  const [formPageFields, setFormPageFields] = useState<
    ReadonlyMap<number, { doc: DocumentId; fields: EditableFormField[] }>
  >(() => new Map());
  const [formEditBusy, setFormEditBusy] = useState(false);
  const [formXfaDialogOpen, setFormXfaDialogOpen] = useState(false);
  const pendingSelectNewFieldRef = useRef<{ page: number; previousIds: Set<FieldId> } | null>(null);
  const [passwordFieldValues, setPasswordFieldValues] = useState<ReadonlyMap<number, string>>(() => new Map());
  const [passwordFieldsCleared, setPasswordFieldsCleared] = useState(false);
  /** The form field the user was in last. */
  const lastFieldRef = useRef<HTMLElement | null>(null);
  const pageInputRef = useRef<HTMLInputElement>(null);
  const shellRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLElement>(null);
  const viewRef = useRef<DocumentViewHandle>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const detailsButtonRef = useRef<HTMLButtonElement>(null);
  const detailsId = useId();
  const signaturesButtonRef = useRef<HTMLButtonElement>(null);
  const signaturesId = useId();

  const document_ = state.kind === "open" ? state.document : null;
  const pageCount = document_?.pages.length ?? 0;
  const permissions = document_?.permissions ?? ALL_PERMISSIONS;
  const search = useSearch({ api: searchApi, doc: document_?.doc, active: searchOpen });
  const linkSource = useMemo(() => (linksApi ? createLinkSource(linksApi) : undefined), [linksApi]);
  const textSource = useMemo(() => (textApi ? createTextSource(textApi) : undefined), [textApi]);
  const handleLayersToggled = useCallback(() => {
    textSource?.invalidate(document_?.doc);
    setLayerRevision((rev) => rev + 1);
    if (searchOpen) refreshSearch.current();
  }, [textSource, document_?.doc, searchOpen]);
  const layers = useLayers(
    layersApi,
    document_?.doc ?? null,
    document_?.session,
    handleLayersToggled,
  );
  const openLayersTab = useCallback(() => {
    setSidebarOpen(true);
    setSidebarTab("layers");
  }, []);
  const getReadAloudSelection = useCallback(() => viewRef.current?.selection() ?? null, []);
  const scrollToReadAloudPage = useCallback((page: number) => {
    setCurrentPage(page);
    viewRef.current?.scrollToPage(page);
  }, []);
  const readAloud = useReadAloud({
    api: speechApi,
    doc: document_?.doc,
    session: document_?.session,
    pageCount,
    currentPage,
    textSource,
    getSelection: getReadAloudSelection,
    onScrollToPage: scrollToReadAloudPage,
  });
  const closeReadAloud = useCallback(() => {
    readAloud.closeBar();
    canvasRef.current?.focus();
  }, [readAloud]);
  const authorName = settingsNow?.authorName ?? "";
  const annotationSource = useMemo(
    () => (annotationsApi ? createAnnotationSource(annotationsApi, authorName) : undefined),
    [annotationsApi, authorName],
  );
  const formSource = useMemo(() => (formsApi ? createFormSource(formsApi) : undefined), [formsApi]);
  /** Suggested form fields (B9-09, #929). */
  const detection = useFieldDetection(formSource, document_?.doc);
  const closeDetection = detection.close;
  const reviewingDetected = detection.review !== null;

  // Per-document view state starts fresh for every newly opened document (nothing is remembered);
  // an edit or saving (B2-02) changes the document shown, not which one it is.
  const [viewedDocument, setViewedDocument] = useState(document_);
  if (viewedDocument !== document_) {
    setViewedDocument(document_);
  }
  if (viewedDocument !== document_ && !sameSession(viewedDocument, document_)) {
    setZoom("fitWidth");
    setLayoutMode("single");
    setContinuous(true);
    setRotation(0);
    setCurrentPage(1);
    setNavHistory(createNavigationHistory());
    setBannerDismissed([]);
    setLayersBannerDismissed(false);
    setLayerRevision(0);
    setSidebarTab("outline");
    setRecoveryDismissed(false);
    setRecalledDismissed(false);
    setRememberPassword(false);
    setDetailsOpen(false);
    setSignaturesDismissed(false);
    setSignaturesOpen(false);
    setSearchOpen(false);
    setLinkHover(null);
    setLinkDialog(null);
    setTextSelected(false);
    setLinkEditDialogState(null);
    setTool(null);
    setCorrectRecognisedTextMode(false);
    setEditingRecognisedWord(null);
    setRecognisedPageStatus(null);
    setEditTextMode(false);
    setEditingLine(null);
    setEditableLinesStatus(null);
    setHint(null);
    setRecorded(null);
    setRedactionSummary(null);
    setRedactionMarks([]);
    setRedactionConfirmOpen(false);
    setFlattenOpen(false);
    setResetFormTarget(null);
    setFormEditMode(false);
    setFormPlacingKind(null);
    setSelectedFormField(null);
    setFormInspectorTab("properties");
    setFormPageFields(new Map());
    setFormXfaDialogOpen(false);
    pendingSelectNewFieldRef.current = null;
    setPasswordFieldValues(new Map());
    setPasswordFieldsCleared(false);
    if (
      dialog === "print" ||
      dialog === "export" ||
      dialog === "privacyExport" ||
      dialog === "sanitize" ||
      dialog === "pageMarks" ||
      dialog === "watermark" ||
      dialog === "encrypt" ||
      dialog === "compress" ||
      dialog === "searchableCopy" ||
      dialog === "sensitive" ||
      dialog === "sign"
    ) {
      setDialog(null);
    }
  }

  useEffect(() => {
    if (hint === null) return;
    const timer = window.setTimeout(() => setHint(null), HINT_MS);
    return () => window.clearTimeout(timer);
  }, [hint]);

  const showHint = (text: string) => setHint((last) => ({ text, id: (last?.id ?? 0) + 1, done: false }));
  /** A hint that says the save is complete: only this one gets the checkmark. */
  const showDoneHint = (text: string) => setHint((last) => ({ text, id: (last?.id ?? 0) + 1, done: true }));
  // Forgetting the password the app remembers for this file (B2-26); the file's new state follows.
  const forgetPassword = onForgetPassword
    ? () => {
        onForgetPassword();
        showHint(strings.password.forgotten);
      }
    : undefined;
  const ocrView = useOcrView({ api: ocrApi, ocr, doc: document_?.doc, currentPage, active, showHint });
  // Scanned pages whose text was recognised since the search ran are searched too, once the
  // recognising has paused for a moment.
  const refreshSearch = useRef(search.refresh);
  useEffect(() => {
    refreshSearch.current = search.refresh;
  });
  useEffect(() => {
    if (!searchOpen || ocrView.versionTotal === 0) return;
    const timer = window.setTimeout(() => refreshSearch.current(), SEARCH_REFRESH_MS);
    return () => window.clearTimeout(timer);
  }, [searchOpen, ocrView.versionTotal]);

  // Text copied from a sensitive document (B3-05) goes on the clipboard through the main process,
  // which keeps it out of Windows' clipboard history and cloud clipboard; from any other document
  // the page writes it, as before.
  const sensitive = document_?.sensitive === true && sensitiveApi !== undefined;
  const copyText = (text: string) => {
    if (!sensitive) {
      navigator.clipboard?.writeText(text).catch(() => {});
      return;
    }
    if (!fitsClipboard(text, LIMITS.maxClipboardTextBytes)) {
      showHint(strings.sensitive.copyTooLarge);
      return;
    }
    sensitiveApi.copy(text).catch(() => showHint(strings.sensitive.copyFailed));
  };
  // What the WebView itself would copy or cut (a form field, a dialog's text) is taken over too,
  // while a sensitive document is shown.
  const copyTextRef = useRef(copyText);
  useEffect(() => {
    copyTextRef.current = copyText;
  });
  useEffect(() => {
    if (!active || !sensitive) return;
    const takeOver = (event: ClipboardEvent) => {
      event.preventDefault();
      const field = document.activeElement;
      const editable =
        (field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement) &&
        field.selectionStart !== null &&
        field.selectionEnd !== null
          ? field
          : null;
      const text = editable
        ? editable.value.slice(editable.selectionStart ?? 0, editable.selectionEnd ?? 0)
        : (window.getSelection()?.toString() ?? "");
      if (text === "") return;
      copyTextRef.current(text);
      if (event.type === "cut" && editable && !editable.readOnly && !editable.disabled) {
        editable.setRangeText("", editable.selectionStart ?? 0, editable.selectionEnd ?? 0, "end");
        // As typing would: a controlled field hears of it.
        editable.dispatchEvent(new Event("input", { bubbles: true }));
      }
    };
    document.addEventListener("copy", takeOver, true);
    document.addEventListener("cut", takeOver, true);
    return () => {
      document.removeEventListener("copy", takeOver, true);
      document.removeEventListener("cut", takeOver, true);
    };
  }, [active, sensitive]);

  /**
   * Copies the selected text (MVP-15), unless the author forbids it (MVP-19). False when none is
   * selected: the key does what it usually does.
   */
  const copySelection = () => {
    const view = viewRef.current;
    if (!view?.hasSelection()) return false;
    if (!permissions.copy) {
      showHint(strings.permissions.copyBlocked);
      return true;
    }
    void view.selectedText().then((text) => {
      if (text) copyText(text);
    });
    return true;
  };

  const getCurrentLocation = useCallback(
    (): NavigationLocation => ({
      page: currentPage,
      scrollTop: canvasRef.current?.scrollTop ?? 0,
      zoom,
      layoutMode,
      continuous,
    }),
    [currentPage, zoom, layoutMode, continuous],
  );

  const recordCurrentNavigation = useCallback(() => {
    if (!document_) return;
    const current = getCurrentLocation();
    setNavHistory((prev) => recordNavigation(prev, current));
  }, [document_, getCurrentLocation]);

  const restoreLocation = (target: NavigationLocation) => {
    if (target.zoom !== zoom) setZoom(target.zoom);
    const contChanged = target.continuous !== undefined && target.continuous !== continuous;
    if (contChanged) setContinuous(target.continuous!);
    const clamped = Math.min(Math.max(target.page, 1), pageCount);
    setCurrentPage(clamped);
    if (target.layoutMode !== undefined && target.layoutMode !== layoutMode) {
      viewRef.current?.scrollToPage(clamped);
    } else {
      if (!contChanged && canvasRef.current) canvasRef.current.scrollTop = target.scrollTop;
      viewRef.current?.scrollToLocation({ page: clamped, scrollTop: target.scrollTop });
    }
  };

  const goBack = () => {
    if (!document_) return;
    const current = getCurrentLocation();
    const result = historyGoBack(navHistory, current);
    if (!result) return;
    setNavHistory(result.nextHistory);
    restoreLocation(result.target);
  };

  const goForward = () => {
    if (!document_) return;
    const current = getCurrentLocation();
    const result = historyGoForward(navHistory, current);
    if (!result) return;
    setNavHistory(result.nextHistory);
    restoreLocation(result.target);
  };

  const goToPage = useCallback(
    (page: number) => {
      const clamped = Math.min(Math.max(page, 1), pageCount);
      setCurrentPage(clamped);
      viewRef.current?.scrollToPage(clamped);
    },
    [pageCount],
  );

  const jumpPage = (page: number) => {
    const clamped = Math.min(Math.max(page, 1), pageCount);
    if (clamped !== currentPage) {
      recordCurrentNavigation();
    }
    goToPage(clamped);
  };

  const jumpToAnnotation = useCallback(
    (pageIndex: number, id: AnnotationId) => {
      const target = Math.min(Math.max(pageIndex + 1, 1), pageCount);
      recordCurrentNavigation();
      goToPage(target);
      viewRef.current?.chooseAnnotation({ page: pageIndex, id });
    },
    [pageCount, recordCurrentNavigation, goToPage],
  );

  // A result of the search of every document was opened here (B3-21): its page, once it is open.
  // The view says which page it shows once it is there.
  const documentOpen = document_ !== null;
  useEffect(() => {
    if (jumpToPage === undefined || !documentOpen) return;
    const target = Math.min(Math.max(jumpToPage, 1), pageCount);
    if (target !== currentPage) {
      queueMicrotask(() => recordCurrentNavigation());
    }
    viewRef.current?.scrollToPage(target);
    onJumped?.();
  }, [jumpToPage, documentOpen, pageCount, onJumped, currentPage, recordCurrentNavigation]);

  // "不記錄此檔案" (#73): asked for whenever the menu opens, so it is never stale. Not offered when
  // the settings say not to record any file (B2-12).
  const recordingAllowed = useSettings()?.settings.recordRecentFiles ?? true;
  const recording =
    recentApi && recordingAllowed && document_?.doc !== undefined ? { api: recentApi, doc: document_.doc } : null;
  const askRecording = () => {
    recording?.api.isRecorded(recording.doc).then(setRecorded, () => setRecorded(null));
  };
  const setRecording = (record: boolean) => {
    recording?.api.setRecorded(recording.doc, record).then(() => setRecorded(record), askRecording);
  };

  const whenOpen = (action: () => void) => () => {
    if (document_) action();
  };

  /**
   * Asks for the window to be full screen or not: at once when no request is on its way, else once
   * the one before it has its answer, so the window ends as asked last. Each answer is shown as it
   * comes (#899).
   */
  const requestFullscreen = useCallback(
    (on: boolean) => {
      const requests = fullscreenRequests.current;
      const idle = requests.settled === requests.latest;
      const request = ++requests.latest;
      requests.wanted = on;
      const send = () =>
        windowApi.setFullscreen(on).then(
          (result) => {
            requests.settled = request;
            requests.answered = result;
            if (request === requests.latest) requests.wanted = result;
            setFullscreen(result);
          },
          () => {
            requests.settled = request;
            if (request === requests.latest) requests.wanted = requests.answered;
          },
        );
      requests.queue = idle ? send() : requests.queue.then(send);
    },
    [windowApi],
  );

  const toggleFullscreen = useCallback(() => {
    requestFullscreen(!fullscreenRequests.current.wanted);
  }, [requestFullscreen]);

  const startPresentation = useCallback(
    (fromCurrentPage: boolean) => {
      if (!document_) return;
      const startPage = fromCurrentPage ? currentPage : 1;
      const alreadyFullscreen = fullscreenRequests.current.wanted;
      wasAlreadyFullscreen.current = alreadyFullscreen;
      originalPageBeforePresentation.current = currentPage;
      if (!alreadyFullscreen) requestFullscreen(true);
      setPresentation({ page: startPage });
    },
    [document_, currentPage, requestFullscreen],
  );

  const closePresentation = useCallback(() => {
    setPresentation(null);
    const orig = originalPageBeforePresentation.current;
    setCurrentPage(orig);
    viewRef.current?.scrollToPage(orig);
    if (!wasAlreadyFullscreen.current) requestFullscreen(false);
  }, [requestFullscreen]);

  const closeSearch = () => {
    search.clear();
    setSearchOpen(false);
    // Focus would otherwise fall back to the page body, outside every region.
    canvasRef.current?.focus();
  };
  // F3 works whether or not the bar is open: it opens the bar and searches right away.
  const findAgain = (direction: 1 | -1) => {
    if (!document_) return;
    setSearchOpen(true);
    search.submit(direction);
  };

  // Every newly selected hit is scrolled to a third of the way down the view.
  const { hits, current } = search.state;
  const currentHit = searchOpen ? hits[current] : undefined;
  const previousHit = useRef<typeof currentHit>(undefined);
  useEffect(() => {
    if (!currentHit) {
      previousHit.current = undefined;
      return;
    }
    if (currentHit !== previousHit.current) {
      const hitPage = currentHit.pageIndex + 1;
      if (hitPage !== currentPage) {
        queueMicrotask(() => recordCurrentNavigation());
      }
      viewRef.current?.revealHit(currentHit);
      previousHit.current = currentHit;
    }
  }, [currentHit, currentPage, recordCurrentNavigation]);

  // Printing needs the worker's pages: not for demo data. Without a document Ctrl+P still does
  // nothing, rather than the WebView printing the app itself.
  const printable = document_?.doc !== undefined && renderer !== undefined;
  const print = () => {
    if (!printable) return;
    if (permissions.print) setDialog("print");
    else showHint(strings.permissions.printBlocked);
  };

  // Exporting needs the worker's pages and the main process (not demo data); the author's
  // permission to copy covers it (MVP-19).
  const exportable = document_?.doc !== undefined && exportApi !== undefined;
  /** The annotation summary (B3-18), where the app has it. */
  const summaryApi =
    document_?.doc !== undefined && exportApi?.exportAnnotationSummary
      ? { exportAnnotationSummary: exportApi.exportAnnotationSummary }
      : undefined;

  const exportXfdf = async () => {
    if (!exportApi?.exportAnnotationsXfdf || document_?.doc === undefined) return;
    try {
      const outcome = await exportApi.exportAnnotationsXfdf({ doc: document_.doc });
      if (outcome.kind === "written") {
        let text = strings.exportXfdf.done(outcome.count);
        if (outcome.skipped > 0) {
          text += strings.exportXfdf.skipped(outcome.skipped);
        }
        if (outcome.truncated) {
          text += strings.exportXfdf.truncated;
        }
        showDoneHint(text);
      } else if (outcome.kind === "empty") {
        if (outcome.skipped > 0) {
          showHint(strings.exportXfdf.emptyWithSkipped(outcome.skipped));
        } else {
          showHint(strings.exportXfdf.empty);
        }
      }
    } catch {
      showHint(strings.exportXfdf.failed());
    }
  };
  const [noExportableFieldsDoc, setNoExportableFieldsDoc] = useState<DocumentId | null>(null);
  const exportFormData = () => {
    const fallbackDoc = document_?.doc;
    if (!exportApi?.exportFormData || fallbackDoc === undefined) return;
    edits.whenSettled(async () => {
      const currentDoc = latestDocument()?.doc ?? fallbackDoc;
      try {
        const outcome = await exportApi.exportFormData!({ doc: currentDoc });
        if (outcome.kind === "written") {
          let text = strings.forms.exportDone(outcome.count);
          if (outcome.truncated) {
            text += strings.forms.exportTruncated;
          }
          if (outcome.severalChoices > 0) {
            // Something the user filled in is not in the file: a warning, not a success.
            showHint(text + strings.forms.exportSeveralChoices(outcome.severalChoices));
          } else {
            showDoneHint(text);
          }
        } else if (outcome.kind === "empty" && outcome.severalChoices > 0) {
          showHint(strings.forms.exportOnlySeveralChoices);
        } else if (outcome.kind === "empty") {
          setNoExportableFieldsDoc(currentDoc);
          showHint(strings.forms.exportEmpty);
        }
      } catch {
        showHint(strings.forms.exportFailed);
      }
    });
  };
  const [importXfdfOutcome, setImportXfdfOutcome] = useState<VisibleXfdfImportOutcome | null>(null);
  const importXfdf = async () => {
    const currentDoc = latestDocument()?.doc ?? document_?.doc;
    if (!exportApi?.pickXfdfImport || !editingApi || currentDoc === undefined) return;
    try {
      const outcome = await exportApi.pickXfdfImport({ doc: currentDoc });
      if (outcome.kind !== "cancelled") {
        setImportXfdfOutcome(outcome);
      }
    } catch {
      showHint(strings.importXfdf.failed);
    }
  };
  const [importFormDataOutcome, setImportFormDataOutcome] =
    useState<VisibleFormDataImportOutcome | null>(null);
  const importFormData = () => {
    const fallbackDoc = document_?.doc;
    if (!exportApi?.pickFormDataImport || fallbackDoc === undefined) return;
    // A value still being typed goes in first: an edit after the file is read makes it stale.
    edits.whenSettled(async () => {
      const currentDoc = latestDocument()?.doc ?? fallbackDoc;
      try {
        const outcome = await exportApi.pickFormDataImport!({ doc: currentDoc });
        if (outcome.kind !== "cancelled") setImportFormDataOutcome(outcome);
      } catch {
        showHint(strings.importFormData.failed);
      }
    });
  };
  /** Pages chosen in the thumbnails to be saved as a file of their own (B2-06). */
  const [exportPreset, setExportPreset] = useState<number[] | null>(null);
  const savePages: SavePages | undefined =
    exportable && document_?.encrypted !== true
      ? {
          allowed: permissions.copy,
          open: (pages) => {
            setExportPreset(pages);
            setDialog("export");
          },
        }
      : undefined;

  // Saving (B2-02) needs the main process, which has the file: not for demo data.
  const doc = document_?.doc;
  const savable = doc !== undefined && savingApi !== undefined;
  const isCertified =
    signatures?.status === "ready" &&
    (signatures.report.hasDocMdp || signatures.report.signatures.some(({ certification }) => certification !== null));
  const saved = (result: SaveResult | null) => {
    if (!result) return;
    // After redacting (B2-20, ADR 0016, ADR 0038): only a file read again without what was removed
    // in visible text or alternate text (and without hitting alt-text limits) is said to be done.
    if (result.redaction) {
      const { places, altTextPlaces, altTextUnchecked } = result.redaction;
      if (places === 0 && altTextPlaces === 0 && !altTextUnchecked) {
        showDoneHint(strings.saving.redactionVerified);
      } else {
        const failureKinds = Number(places > 0) + Number(altTextPlaces > 0) + Number(altTextUnchecked);
        if (failureKinds > 1) {
          showHint(strings.saving.redactionCombinedFailed(places, altTextPlaces, altTextUnchecked));
        } else if (places > 0) {
          showHint(strings.saving.redactionFailed(places));
        } else if (altTextPlaces > 0) {
          showHint(strings.saving.redactionAltTextFailed(altTextPlaces));
        } else {
          showHint(strings.saving.redactionAltTextUnchecked);
        }
      }
    } else if (result.incremental) {
      // The removed text is still in the file: a warning, not a success.
      // A certified document may be changed only as far as its author allowed: appending the
      // changes does not keep that signature by itself.
      showHint(isCertified ? strings.saving.savedIncrementalCertified : strings.saving.savedIncremental);
    } else {
      showDoneHint(strings.saving.saved);
    }
  };
  // A value still being typed in a field of the form is part of what is saved (B2-09), and the
  // edit that sent it gave the document a new id: saving looks at the document as it is then.
  const [ownEdits] = useState(() => new FieldEdits());
  const edits = fieldEdits ?? ownEdits;
  const latestDocument = () => latest?.() ?? (doc !== undefined ? { doc, unsaved: document_?.unsaved === true } : undefined);
  const save = () => {
    if (!savable) return;
    edits.whenSettled(
      () => {
        const now = latestDocument();
        if (now?.unsaved) savingApi.save(now.doc).then(saved, setSaveFailed);
      },
      { keepFocus: true },
    );
  };
  const saveAs = () => {
    setSaveFailed(null);
    if (!savable) return;
    edits.whenSettled(
      () => {
        const now = latestDocument();
        if (now) savingApi.saveAs(now.doc).then(saved, setSaveFailed);
      },
      { keepFocus: true },
    );
  };

  // Page management (B2-05) needs the main process too. The author's permission to assemble or
  // change the document covers it (MVP-19).
  // The pages of another file (B2-06): asked for in the main process's dialog; a file that needs
  // a password gets it asked here, one try after another until it opens or the user gives up.
  const [sourcePassword, setSourcePassword] = useState<{
    wrong: boolean;
    answer: (password: string | null) => void;
  } | null>(null);
  const [sourceLayersConfirm, setSourceLayersConfirm] = useState<{
    answer: (confirm: boolean) => void;
  } | null>(null);
  const [replacePagesState, setReplacePagesState] = useState<{
    first: number;
    count: number;
    source: PagesSource;
    answer: (range: { from: number; to: number } | null) => void;
  } | null>(null);

  const pickSource = async (): Promise<PagesSource | null> => {
    const api = editingApi;
    if (!api?.pickPagesSource || doc === undefined) return null;
    let source: PagesSource | null;
    try {
      source = await api.pickPagesSource(doc);
    } catch (error) {
      if (errorCodeOf(error) !== "encrypted" || !api.unlockPagesSource) throw error;
      source = null;
      for (let wrong = false; ; wrong = true) {
        const password = await new Promise<string | null>((answer) => setSourcePassword({ wrong, answer }));
        if (password === null) break;
        try {
          source = await api.unlockPagesSource(doc, password);
          break;
        } catch (failure) {
          if (errorCodeOf(failure) !== "encrypted") {
            setSourcePassword(null);
            throw failure;
          }
        }
      }
      setSourcePassword(null);
    }
    return source;
  };

  const insertFrom = async (at: number): Promise<number | null> => {
    const api = editingApi;
    if (!api?.pickPagesSource || doc === undefined) return null;
    const source = await pickSource();
    if (!source) return null;
    if (source.hasLayers) {
      const proceed = await new Promise<boolean>((answer) => setSourceLayersConfirm({ answer }));
      setSourceLayersConfirm(null);
      if (!proceed) return null;
    }
    const edit: Edit = { kind: "insertPages", at, source: source.source };
    await api.applyEdit(doc, edit);
    setNavHistory((prev) => adjustHistoryForEdit(prev, edit, pageCount, source.pages));
    return source.pages;
  };

  const replacePages = async (first: number, count: number): Promise<number | null> => {
    const api = editingApi;
    if (!api?.pickPagesSource || doc === undefined) return null;
    const source = await pickSource();
    if (!source) return null;
    const range = await new Promise<{ from: number; to: number } | null>((answer) =>
      setReplacePagesState({ first, count, source, answer }),
    );
    setReplacePagesState(null);
    if (!range) return null;
    const edit: Edit = {
      kind: "replacePages",
      first,
      count,
      source: source.source,
      from: range.from,
      to: range.to,
    };
    await api.applyEdit(doc, edit);
    setNavHistory((prev) => adjustHistoryForEdit(prev, edit, pageCount));
    return range.to - range.from + 1;
  };

  const [scanInsert, setScanInsert] = useState<{
    doc: DocumentId;
    at: number;
    resolve: (inserted: number | null) => void;
  } | null>(null);

  const insertFromScanner = (at: number): Promise<number | null> => {
    if (!scanApi || !editingApi || doc === undefined) return Promise.resolve(null);
    return new Promise<number | null>((resolve) => {
      setScanInsert({ doc, at, resolve });
    });
  };

  const pageEditing: PageEditing | undefined =
    doc !== undefined && editingApi !== undefined
      ? {
          allowed: permissions.assemble || permissions.modify,
          cropAllowed: permissions.modify,
          apply: async (edit) => {
            await editingApi.applyEdit(doc, edit);
            setNavHistory((prev) => adjustHistoryForEdit(prev, edit, pageCount));
          },
          insertFrom: editingApi.pickPagesSource ? insertFrom : undefined,
          insertFromScanner: scanApi ? insertFromScanner : undefined,
          replace: editingApi.pickPagesSource ? replacePages : undefined,
        }
      : undefined;
  const outlineEditing =
    doc !== undefined && editingApi !== undefined
      ? {
          allowed: permissions.modify,
          apply: (edit: Edit) => editingApi.applyEdit(doc, edit),
        }
      : undefined;
  // Undo and redo (B2-05). A document opened with a password needs it again to undo (#94): the
  // first try, without one, fails with `encrypted`, and the password is asked for.
  const undoable = pageEditing !== undefined && document_?.canUndo === true;
  const redoable = pageEditing !== undefined && document_?.canRedo === true;
  const [undoPassword, setUndoPassword] = useState<{ wrong: boolean } | null>(null);
  const undo = (password?: string) => {
    if (!undoable) return;
    editingApi!.undo(doc!, password).then(
      () => setUndoPassword(null),
      (error: unknown) => {
        if (errorCodeOf(error) === "encrypted") {
          setUndoPassword({ wrong: password !== undefined });
        } else {
          setUndoPassword(null);
          showHint(strings.pages.failed);
        }
      },
    );
  };
  const redo = () => {
    if (redoable) editingApi!.redo(doc!).catch(() => showHint(strings.pages.failed));
  };
  // Filling in the form (B2-09); the author's permission to fill in forms covers it, and flattening (MVP-19).
  const fillForms = permissions.fillForms && doc !== undefined && editingApi !== undefined;
  // One value after another: each edit gives the document a new id, which the next one must use.
  const applyFieldEdit = async (edit: Edit, started?: (doc: DocumentId) => void): Promise<void> => {
    const before = latestDocument();
    if (!before || !editingApi) throw new Error("no document");
    started?.(before.doc);
    await editingApi.applyEdit(before.doc, edit);
    // The document the edit made is announced on the open-events channel, which a big
    // document's announcement reaches a moment after the answer: the next edit and saving
    // need it.
    if (latest) await until(() => latest()?.doc !== before.doc);
  };
  const editField = (edit: Edit, started?: (doc: DocumentId) => void): Promise<void> => {
    if (!fillForms) return Promise.reject(new Error("the fields cannot be changed"));
    return edits
      .run(() => applyFieldEdit(edit, started))
      .catch((error: unknown) => {
        showHint(errorCodeOf(error) === "limitExceeded" ? strings.pages.saveFirst : strings.forms.failed);
        throw error;
      });
  };
  // A field's value goes to the form's scripts while the user has them on (#908, ADR 0045).
  const formScripts = useFormScripts({
    api: formsApi?.scripts,
    doc,
    session: document_?.session,
    hasForm: fillForms && document_?.hasForm === true,
    recoveryPending: (document_?.recovery ?? "none") !== "none",
    edits,
    latestDoc: () => latestDocument()?.doc,
    apply: applyFieldEdit,
    showHint,
  });
  const fillField = (edit: Edit, started?: (doc: DocumentId) => void): Promise<boolean | void> =>
    edit.kind === "setFieldValue" && fillForms ? formScripts.fill(edit, started) : editField(edit, started);
  // The bar goes with the user's choice: they go on where they were filling in the form.
  const returnToForm = () => {
    const box = lastFieldRef.current;
    (box?.isConnected ? box : canvasRef.current)?.focus();
  };
  const { kind: scriptsKind, status: scriptsStatus, offered: scriptsOffered } = formScripts.view;
  const formScriptsEntry =
    scriptsStatus === "stopped" || (scriptsKind !== null && !scriptsOffered)
      ? { status: scriptsStatus, onToggle: scriptsStatus === "on" ? formScripts.turnOff : formScripts.turnOn }
      : null;
  const setPasswordFieldValue = useCallback((fieldId: number, value: string) => {
    setPasswordFieldValues((prev) => {
      const next = new Map(prev);
      next.set(fieldId, value);
      return next;
    });
  }, []);
  // Flattened, the document is to be saved as another file: where is asked next (by the system).
  const flatten = () => {
    setFlattenOpen(false);
    editField({ kind: "flattenForm" }).then(
      () => {
        setPasswordFieldValues(new Map());
        setPasswordFieldsCleared(false);
        saveAs();
      },
      () => showHint(strings.forms.flattenFailed),
    );
  };
  const openResetForm = async () => {
    const currentDoc = latestDocument()?.doc ?? doc;
    if (currentDoc === undefined || !formSource) return;
    try {
      const groups = new Set<number>();
      const documentGroups = new Set<number>();
      const batchSize = 16;
      for (let start = 0; start < pageCount; start += batchSize) {
        const end = Math.min(start + batchSize, pageCount);
        const batch = await Promise.all(
          Array.from({ length: end - start }, (_, offset) => formSource.fields(currentDoc, start + offset)),
        );
        for (const pageFields of batch) {
          for (const field of pageFields) {
            if (!field.readOnly) {
              groups.add(field.group);
              if (!field.password) {
                documentGroups.add(field.group);
              }
            }
          }
        }
      }
      if ((latestDocument()?.doc ?? doc) !== currentDoc) return;
      if (groups.size === 0) {
        showHint(strings.forms.resetEmpty);
        return;
      }
      setResetFormTarget({ count: groups.size, hasDocumentFields: documentGroups.size > 0 });
    } catch {
      showHint(strings.forms.resetFailed);
    }
  };
  const resetForm = () => {
    const target = resetFormTarget;
    setResetFormTarget(null);
    const clearPasswords = () => {
      setPasswordFieldValues(new Map());
      setPasswordFieldsCleared(true);
    };
    if (!target?.hasDocumentFields) {
      clearPasswords();
      showDoneHint(strings.forms.resetDone);
      return;
    }
    editField({ kind: "resetForm" }).then(
      () => {
        clearPasswords();
        showDoneHint(strings.forms.resetDone);
      },
      () => showHint(strings.forms.resetFailed),
    );
  };
  // Highlighter marks, notes and inline text boxes (B2-07, B2-30, #719).
  const annotations = useAnnotations({
    doc,
    api: annotationsApi,
    pageSizeOf: (index) => document_?.pages[index],
    editing: editingApi,
    edits,
    latest,
    allowed: permissions.annotate,
    view: viewRef,
    onProblem: showHint,
  });
  const inlineTextBoxRef = useRef<InlineTextEditorHandle | null>(null);
  const setInlineTextBoxEditor = useCallback((handle: InlineTextEditorHandle | null) => {
    inlineTextBoxRef.current = handle;
  }, []);
  const inlineTextBoxSession: InlineTextBoxSession = useMemo(
    () => ({
      target: annotations.textBox,
      lastFamily: annotations.lastFamily,
      setEditor: setInlineTextBoxEditor,
      onSave: annotations.saveTextBox,
      onCancel: annotations.closeTextBox,
    }),
    [annotations.textBox, annotations.lastFamily, setInlineTextBoxEditor, annotations.saveTextBox, annotations.closeTextBox],
  );
  // Register the active inline text box with `edits` so Ctrl+S, Ctrl+Shift+S, tab close, and
  // window close commit typed words first (#719).
  useEffect(() => {
    if (!annotations.textBox) return;
    return edits.registerFlusher(() => inlineTextBoxRef.current?.commit({ restoreFocus: false }) ?? Promise.resolve(true));
  }, [annotations.textBox, edits]);
  const recognisedEditorRef = useRef<InlineTextEditorHandle | null>(null);
  const setRecognisedEditor = useCallback((handle: InlineTextEditorHandle | null) => {
    recognisedEditorRef.current = handle;
  }, []);
  useEffect(() => {
    if (!editingRecognisedWord) return;
    return edits.registerFlusher(() => recognisedEditorRef.current?.commit({ restoreFocus: false }) ?? Promise.resolve(true));
  }, [editingRecognisedWord, edits]);
  const lineEditorRef = useRef<InlineTextEditorHandle | null>(null);
  const setLineEditor = useCallback((handle: InlineTextEditorHandle | null) => {
    lineEditorRef.current = handle;
  }, []);
  useEffect(() => {
    if (!editingLine) return;
    return edits.registerFlusher(() => lineEditorRef.current?.commit({ restoreFocus: false }) ?? Promise.resolve(true));
  }, [editingLine, edits]);
  // Commit an active inline text box when switching away from this tab.
  const prevTabActiveRef = useRef(active);
  useEffect(() => {
    if (prevTabActiveRef.current && !active && inlineTextBoxRef.current) {
      void inlineTextBoxRef.current.commit({ restoreFocus: false });
    }
    prevTabActiveRef.current = active;
  }, [active]);
  const commitActiveTextBox = () => {
    if (inlineTextBoxRef.current) void inlineTextBoxRef.current.commit({ restoreFocus: false });
    setCorrectRecognisedTextMode(false);
    setEditingRecognisedWord(null);
    setEditTextMode(false);
    setEditingLine(null);
  };
  // How the pen draws (B2-08).
  const [ink, setInk] = useState<{ color: InkColor; width: InkWidth }>({ color: "black", width: "medium" });
  const toolOn = annotations.enabled ? tool : null;
  const togglePen = () => {
    commitActiveTextBox();
    if (tool?.kind === "pen") {
      setTool(null);
    } else {
      setTool({ kind: "pen", ...ink });
      showHint(strings.annotations.penOn);
    }
  };
  // The text box tool (B2-30, #719): a click on a page starts typing directly on the page.
  const toggleTextBox = () => {
    commitActiveTextBox();
    if (tool?.kind === "textBox") {
      setTool(null);
    } else {
      setTool({ kind: "textBox" });
      showHint(strings.annotations.textBoxOn);
    }
  };
  // The security redaction tool (B2-21, ADR 0016).
  const toggleRedaction = () => {
    commitActiveTextBox();
    if (tool?.kind === "redaction") {
      setTool(null);
    } else {
      setTool({ kind: "redaction" });
      showHint(strings.redaction.toolOn);
    }
  };
  // The link tool (Issue #588, B6-03).
  const toggleLink = () => {
    commitActiveTextBox();
    if (tool?.kind === "link") {
      setTool(null);
    } else {
      setTool({ kind: "link" });
      showHint(strings.links.toolOn);
    }
  };

  const linkEditDocumentRef = useRef(document_);
  useEffect(() => {
    linkEditDialogRef.current = linkEditDialogState;
    linkEditDocumentRef.current = document_;
  });

  const confirmLinkEdit = async (target: NewLinkTarget) => {
    if (!linkEditDialogState || !editingApi || doc === undefined) return;
    const state = linkEditDialogState;
    const openedDoc = document_;
    try {
      if (state.mode === "add") {
        await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
          kind: "addLink",
          page: state.page,
          rect: state.rect,
          target,
        });
      } else {
        await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
          kind: "setLinkTarget",
          link: state.link.id,
          target,
        });
      }
      if (linkEditDialogRef.current === state && linkEditCancelledRef.current !== state) {
        setLinkEditDialogState(null);
      }
    } catch (err) {
      if (
        linkEditDialogRef.current === state &&
        linkEditCancelledRef.current !== state &&
        sameSession(openedDoc, linkEditDocumentRef.current)
      ) {
        throw err;
      }
      if (sameSession(openedDoc, linkEditDocumentRef.current)) {
        showHint(strings.annotations.failed);
      }
    }
  };

  const deleteLinkDirectly = async (link: PageLink) => {
    if (!editingApi || doc === undefined) return;
    try {
      await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
        kind: "deleteLink",
        link: link.id,
      });
    } catch {
      showHint(strings.annotations.failed);
    }
  };

  const deleteLinkFromDialog = async () => {
    if (!linkEditDialogState || linkEditDialogState.mode !== "edit" || !editingApi || doc === undefined) return;
    const link = linkEditDialogState.link;
    setLinkEditDialogState(null);
    await deleteLinkDirectly(link);
  };

  const addLinkFromSelection = async () => {
    if (!viewRef.current || !editingApi || doc === undefined || !permissions.annotate) return;
    const marks = await viewRef.current.highlightMarks();
    if (marks.length !== 1) {
      showHint(strings.links.crossPageNotAllowed);
      return;
    }
    const mark = marks[0];
    if (!mark || mark.quads.length === 0) return;
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const q of mark.quads) {
      minX = Math.min(minX, q.ul.x, q.ur.x, q.ll.x, q.lr.x);
      maxX = Math.max(maxX, q.ul.x, q.ur.x, q.ll.x, q.lr.x);
      minY = Math.min(minY, q.ul.y, q.ur.y, q.ll.y, q.lr.y);
      maxY = Math.max(maxY, q.ul.y, q.ur.y, q.ll.y, q.lr.y);
    }
    const minSide = LIMITS.minLinkSidePt ?? 4;
    const width = Math.max(maxX - minX, minSide);
    const height = Math.max(maxY - minY, minSide);
    const rect: Rect = {
      x0: Math.round(minX * 100) / 100,
      y0: Math.round(minY * 100) / 100,
      x1: Math.round((minX + width) * 100) / 100,
      y1: Math.round((minY + height) * 100) / 100,
    };
    setLinkEditDialogState({
      mode: "add",
      page: mark.page,
      rect,
    });
  };
  // How the shape tool draws (B4-05, B7-10).
  const [shapeStyle, setShapeStyle] = useState<{
    kind: ShapeToolKind;
    color: InkColor;
    width: InkWidth;
    cloudy: boolean;
  }>({
    kind: "rectangle",
    color: "black",
    width: "medium",
    cloudy: false,
  });
  const shapeHintFor = (kind: ShapeToolKind) =>
    kind === "polygon" || kind === "polyLine"
      ? strings.annotations.polygonOn(strings.annotations.shapeKinds[kind])
      : strings.annotations.shapeOn(strings.annotations.shapeKinds[kind]);
  const toggleShape = () => {
    commitActiveTextBox();
    if (tool?.kind === "shape") {
      setTool(null);
    } else {
      setTool({
        kind: "shape",
        shapeKind: shapeStyle.kind,
        color: shapeStyle.color,
        width: shapeStyle.width,
        cloudy: shapeStyle.cloudy,
      });
      showHint(shapeHintFor(shapeStyle.kind));
    }
  };
  const changeShapeKind = (kind: ShapeToolKind) => {
    commitActiveTextBox();
    const next = { ...shapeStyle, kind };
    setShapeStyle(next);
    setTool({
      kind: "shape",
      shapeKind: kind,
      color: next.color,
      width: next.width,
      cloudy: next.cloudy,
    });
    showHint(shapeHintFor(kind));
  };
  const changeShapeColor = (color: InkColor) => {
    commitActiveTextBox();
    const next = { ...shapeStyle, color };
    setShapeStyle(next);
    setTool({
      kind: "shape",
      shapeKind: next.kind,
      color,
      width: next.width,
      cloudy: next.cloudy,
    });
  };
  const changeShapeWidth = (width: InkWidth) => {
    commitActiveTextBox();
    const next = { ...shapeStyle, width };
    setShapeStyle(next);
    setTool({
      kind: "shape",
      shapeKind: next.kind,
      color: next.color,
      width,
      cloudy: next.cloudy,
    });
  };
  const changeShapeCloudy = (cloudy: boolean) => {
    commitActiveTextBox();
    const next = { ...shapeStyle, cloudy };
    setShapeStyle(next);
    setTool({
      kind: "shape",
      shapeKind: next.kind,
      color: next.color,
      width: next.width,
      cloudy,
    });
  };
  const inkStyle = (change: Partial<{ color: InkColor; width: InkWidth }>) => {
    const next = { ...ink, ...change };
    setInk(next);
    if (tool?.kind === "pen") setTool({ kind: "pen", ...next });
    if (tool?.kind === "symbol") setTool({ kind: "symbol", symbol: tool.symbol, color: next.color });
  };
  const chooseStamp = (stamp: StampName) => {
    commitActiveTextBox();
    setTool({ kind: "stamp", stamp });
    showHint(strings.annotations.placeStamp(strings.annotations.stamps[stamp]));
  };
  const chooseSymbol = (symbol: SymbolKind) => {
    commitActiveTextBox();
    setTool({ kind: "symbol", symbol, color: ink.color });
    showHint(strings.annotations.placeSymbol(strings.annotations.symbols[symbol]));
  };
  // A picture of the user's own: asked for in the system's dialog, made into a stamp picture of
  // the document by the main process (the path never comes here).
  const choosePicture = () => {
    commitActiveTextBox();
    if (!annotationsApi?.pickStampImage || doc === undefined) return;
    annotationsApi.pickStampImage(doc).then(
      (picture) => {
        if (!picture) return;
        setTool({ kind: "picture", picture });
        showHint(strings.annotations.placePicture);
      },
      (error: unknown) => {
        const code = errorCodeOf(error);
        showHint(
          code === "limitExceeded"
            ? strings.annotations.tooManyPictures
            : code === "tooLarge"
              ? strings.annotations.pictureTooLarge
              : strings.annotations.pictureFailed,
        );
      },
    );
  };
  // Esc puts the tool away; Enter puts a stamp in the middle of the page being read, for those who
  // cannot point.
  const chosenPage = document_?.pages[currentPage - 1];
  const edit = annotations.edit;
  useEffect(() => {
    if (!tool || !active) return;
    // Esc comes after an open menu has had it: that only closes the menu.
    const onEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) {
        event.preventDefault();
        setTool(null);
      }
    };
    // Enter is the stamp's (or the text box's) only where the user is looking at the page, or at
    // the tool's own button (which gets the focus back when its menu closes); elsewhere it does
    // what it does. It comes before the button sees it: Enter on the stamp's button would open its
    // menu.
    const onEnter = (event: KeyboardEvent) => {
      if (event.key !== "Enter" || tool.kind === "pen" || tool.kind === "shape" || !chosenPage || !edit) return;
      const target = event.target;
      const here =
        !(target instanceof Element) ||
        target === document.body ||
        target.closest('[data-region="canvas"], [data-stamp-button], [data-text-box-button], [data-link-button], [data-redact-button]') !== null;
      // A form field on the page (B2-09) keeps its Enter.
      const typing = target instanceof Element && target.closest("input, textarea, select") !== null;
      // With the link tool on, Enter on one of the page's links edits that link (B6-03, #890): taken
      // here, it would put a new link in the middle of the page and turn the tool off before the
      // link saw it. With the stamp, picture, text box and redaction tools the link still never
      // gets the Enter, so it is not followed (pen and shape return above and leave Enter to what
      // has the focus, as with no tool on).
      const ownLink =
        tool.kind === "link" &&
        target instanceof Element &&
        target.closest('[data-region="canvas"] [data-link]') !== null;
      if (!here || typing || ownLink) return;
      event.preventDefault();
      const middle = { x: chosenPage.widthPt / 2, y: chosenPage.heightPt / 2 };
      if (tool.kind === "textBox") {
        annotations.newTextBox(currentPage - 1, middle, { centered: true });
      } else if (tool.kind === "stamp") {
        edit({ kind: "addStamp", page: currentPage - 1, rect: stampRectAt(middle, chosenPage), stamp: tool.stamp });
      } else if (tool.kind === "symbol") {
        edit({
          kind: "addSymbol",
          page: currentPage - 1,
          rect: symbolRectAt(middle, chosenPage),
          symbol: tool.symbol,
          color: tool.color,
        });
      } else if (tool.kind === "redaction") {
        edit({
          kind: "addRedaction",
          page: currentPage - 1,
          rect: redactionRectAt(middle, chosenPage),
        });
      } else if (tool.kind === "link") {
        setLinkEditDialogState({
          mode: "add",
          page: currentPage - 1,
          rect: linkRectAt(middle, chosenPage),
        });
      } else {
        edit({
          kind: "addImageStamp",
          page: currentPage - 1,
          rect: pictureRectAt(middle, chosenPage, tool.picture),
          image: tool.picture.image,
        });
      }
      setTool(null);
    };
    window.addEventListener("keydown", onEscape);
    window.addEventListener("keydown", onEnter, true);
    return () => {
      window.removeEventListener("keydown", onEscape);
      window.removeEventListener("keydown", onEnter, true);
    };
  }, [tool, active, chosenPage, currentPage, edit, annotations]);

  // Esc exits fullscreen when no dialogs, menus, tools, or search are open (B4-03).
  useEffect(() => {
    if (!correctRecognisedTextMode || editingRecognisedWord !== null || !active) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.preventDefault();
      setCorrectRecognisedTextMode(false);
      setEditingRecognisedWord(null);
    };
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, [correctRecognisedTextMode, editingRecognisedWord, active]);

  // Esc turns "edit text" off (B7-13), when no line's editor is open: that one takes the Esc first.
  useEffect(() => {
    if (!editTextMode || editingLine !== null || !active) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.preventDefault();
      setEditTextMode(false);
      setEditingLine(null);
    };
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, [editTextMode, editingLine, active]);

  // Esc in Form Edit Mode (B7-05, #687): first cancels field placement or clears selection;
  // pressing Esc again exits Form Edit Mode and returns focus to the canvas.
  useEffect(() => {
    if (!formEditMode || !active) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (dialog !== null || linkDialog !== null || searchOpen || formXfaDialogOpen) return;
      event.preventDefault();
      if (reviewingDetected) {
        closeDetection();
      } else if (formPlacingKind !== null) {
        setFormPlacingKind(null);
      } else if (selectedFormField !== null) {
        setSelectedFormField(null);
      } else {
        setFormEditMode(false);
        canvasRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, [
    formEditMode,
    active,
    dialog,
    linkDialog,
    searchOpen,
    formXfaDialogOpen,
    reviewingDetected,
    closeDetection,
    formPlacingKind,
    selectedFormField,
  ]);

  useEffect(() => {
    if (!fullscreen || presentation !== null || !active) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (
        dialog !== null ||
        linkDialog !== null ||
        detailsOpen ||
        signaturesOpen ||
        searchOpen ||
        readAloud.open ||
        tool !== null ||
        correctRecognisedTextMode ||
        editTextMode ||
        formEditMode ||
        annotations.textBox !== null
      ) {
        return;
      }
      event.preventDefault();
      requestFullscreen(false);
    };
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, [
    fullscreen,
    presentation,
    active,
    dialog,
    linkDialog,
    detailsOpen,
    signaturesOpen,
    searchOpen,
    readAloud.open,
    tool,
    correctRecognisedTextMode,
    editTextMode,
    formEditMode,
    annotations.textBox,
    requestFullscreen,
  ]);
  // Changes an earlier run of the app left for the file (B2-13): made again or discarded. The tab's
  // new state comes on the open-events channel.
  const recovery = document_?.recovery ?? "none";
  const recoveryShown = !recoveryDismissed && doc !== undefined && editingApi !== undefined;
  const answerRecovery = (restore: boolean) => {
    if (doc === undefined || editingApi === undefined) return;
    setRecoveryBusy(true);
    (restore ? editingApi.recover(doc) : editingApi.discardRecovered(doc))
      .catch((error: unknown) =>
        // Restoring is refused while the document has edits of its own.
        showHint(restore && errorCodeOf(error) === "invalidArgument" ? strings.recovery.ownChanges : strings.recovery.failed),
      )
      .finally(() => setRecoveryBusy(false));
  };
  // Deleting pages can leave the page being read past the end.
  if (pageCount > 0 && currentPage > pageCount) setCurrentPage(pageCount);

  // Drops history entries exceeding page count if page count changed from an imprecise edit or undo/redo
  const prevPageCountRef = useRef(pageCount);
  useEffect(() => {
    if (pageCount !== prevPageCountRef.current) {
      prevPageCountRef.current = pageCount;
      setNavHistory((prev) => clampHistoryToPageCount(prev, pageCount));
    }
  }, [pageCount]);

  // Mouse button 3 and 4 (back and forward).
  // PreventDefault stops WebView2 from navigating the webview and reloading.
  const goBackRef = useRef(goBack);
  const goForwardRef = useRef(goForward);
  useEffect(() => {
    goBackRef.current = goBack;
    goForwardRef.current = goForward;
  });
  useEffect(() => {
    if (!active) return;
    const onMouseDown = (event: MouseEvent) => {
      if (event.button === 3 || event.button === 4) event.preventDefault();
    };
    const onMouseUp = (event: MouseEvent) => {
      if (event.button === 3) {
        event.preventDefault();
        goBackRef.current();
      } else if (event.button === 4) {
        event.preventDefault();
        goForwardRef.current();
      }
    };
    const onAuxClick = (event: MouseEvent) => {
      if (event.button === 3 || event.button === 4) event.preventDefault();
    };
    window.addEventListener("mousedown", onMouseDown);
    window.addEventListener("mouseup", onMouseUp);
    window.addEventListener("auxclick", onAuxClick);
    return () => {
      window.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("mouseup", onMouseUp);
      window.removeEventListener("auxclick", onAuxClick);
    };
  }, [active]);

  useShortcuts({
    open: onOpen,
    // Always taken, even with nothing to save: the WebView would otherwise save the page.
    save,
    saveAs,
    undo: whenOpen(() => undo()),
    redo: whenOpen(redo),
    close: onClose,
    print,
    copy: () => !hasPageSelection() && copySelection(),
    // Inline: focusing the field uses a ref, which must not be touched during render.
    search: () => {
      if (!document_) return;
      setSearchOpen(true);
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    },
    readAloud: () => {
      if (!document_ || !speechApi) return;
      readAloud.toggleBar();
    },
    findNext: () => findAgain(1),
    findPrevious: () => findAgain(-1),
    zoomIn: whenOpen(() => setZoom((z) => stepZoom(z, 1, fitPercent))),
    zoomOut: whenOpen(() => setZoom((z) => stepZoom(z, -1, fitPercent))),
    fitPage: whenOpen(() => setZoom("fitPage")),
    actualSize: whenOpen(() => setZoom(100)),
    fitWidth: whenOpen(() => setZoom("fitWidth")),
    rotateCw: whenOpen(() => setRotation((r) => rotate(r, 1))),
    rotateCcw: whenOpen(() => setRotation((r) => rotate(r, -1))),
    goToPage: () => {
      if (document_) pageInputRef.current?.focus();
    },
    // Inline rather than through whenOpen: goToPage uses a ref, which must not be touched during render.
    firstPage: () => {
      if (document_) goToPage(1);
    },
    lastPage: () => {
      if (document_) goToPage(pageCount);
    },
    historyBack: () => {
      goBack();
      return true;
    },
    historyForward: () => {
      goForward();
      return true;
    },
    toggleSidebar: () => setSidebarOpen((open) => !open),
    nextRegion: () => focusRegion(shellRef.current, 1),
    previousRegion: () => focusRegion(shellRef.current, -1),
    fullscreen: () => {
      toggleFullscreen();
    },
    presentation: whenOpen(() => startPresentation(false)),
    presentationCurrent: whenOpen(() => startPresentation(true)),
    help: () => setDialog("shortcuts"),
    searchAll: () => textIndex?.openSearchAll(),
    commandPalette: () => {
      if (
        dialog !== null ||
        linkDialog !== null ||
        printJob !== null ||
        redactionConfirmOpen ||
        findPersonalDataOpen ||
        flattenOpen ||
        resetFormTarget !== null ||
        importFormDataOutcome !== null ||
        formXfaDialogOpen
      ) {
        return false;
      }
      setDialog("commandPalette");
    },
  }, active && presentation === null);

  /**
   * Links inside the document jump right away. A web link is described by the main process
   * first (from its id) and opened only after the user confirms; a blocked one only says why.
   */
  const activateLink = (link: PageLink) => {
    const target = link.target;
    if (target.kind === "page") {
      jumpPage(target.pageIndex + 1);
    } else if (target.kind === "blocked") {
      setLinkDialog({ kind: "blocked", action: target.action, content: target.target });
    } else if (linksApi && document_?.doc !== undefined) {
      const doc = document_.doc;
      linksApi.describeLink(doc, link.id).then(
        (preview) =>
          setLinkDialog({
            kind: "confirm",
            key: `page:${link.id.pageIndex}:${link.id.index}`,
            preview,
            open: () => linksApi.openLink(doc, link.id),
          }),
        // The document closed or the worker failed: there is nothing to confirm.
        () => {},
      );
    }
  };

  /** The same for outline items that point outside the document (#49). */
  const openOutlineLink = (item: number, target: Exclude<LinkTarget, { kind: "page" }>) => {
    if (target.kind === "blocked") {
      setLinkDialog({ kind: "blocked", action: target.action, content: target.target });
    } else if (linksApi && document_?.doc !== undefined) {
      const doc = document_.doc;
      linksApi.describeOutlineLink(doc, item).then(
        (preview) =>
          setLinkDialog({
            kind: "confirm",
            key: `outline:${item}`,
            preview,
            open: () => linksApi.openOutlineLink(doc, item),
          }),
        () => {},
      );
    }
  };

  /**
   * The same for the web address of a remote reference, from the blocked-content details
   * (B3-08, ADR 0022): the app never loads it, and the browser opens it only once confirmed.
   */
  const openRemoteAddress = (index: number) => {
    if (!linksApi || document_?.doc === undefined) return;
    const doc = document_.doc;
    linksApi.describeRemoteAddress(doc, index).then(
      (preview) =>
        setLinkDialog({
          kind: "confirm",
          key: `remote:${index}`,
          preview,
          open: () => linksApi.openRemoteAddress(doc, index),
        }),
      () => {},
    );
  };

  const findings = document_?.findings ?? [];
  const scanComplete = document_?.scanComplete ?? true;
  const blockedByForm = formScripts.view.blocked;
  const bannerSays = JSON.stringify([findings, scanComplete, blockedByForm]);
  const bannerShown =
    document_ !== null && hasBannerContent(findings, scanComplete, blockedByForm) && !bannerDismissed.includes(bannerSays);
  const closeDetails = () => {
    setDetailsOpen(false);
    detailsButtonRef.current?.focus();
  };
  const signatureReport = signatures?.status === "ready" ? signatures.report : null;
  const signaturesShown = document_ !== null && signatureReport !== null && !signaturesDismissed;
  const closeSignatures = () => {
    setSignaturesOpen(false);
    signaturesButtonRef.current?.focus();
  };

  // Security redaction (B2-21, ADR 0016).
  useEffect(() => {
    if (!annotationsApi?.getRedactionSummary || !annotationSource || doc === undefined) {
      return;
    }
    let current = true;
    annotationsApi.getRedactionSummary(doc).then(
      (summary) => {
        if (!current) return;
        setRedactionSummary(summary);
        if (summary.marks === 0) {
          setRedactionMarks([]);
          return;
        }
        const promises = Array.from({ length: pageCount }, (_, i) =>
          annotationSource.annotations(doc, i),
        );
        Promise.all(promises).then(
          (pagesAnnots) => {
            if (!current) return;
            const items: RedactionMarkItem[] = [];
            pagesAnnots.forEach((annots, pageIndex) => {
              for (const a of annots) {
                if (a.kind === "redaction") {
                  items.push({ page: pageIndex, annotation: a });
                }
              }
            });
            setRedactionMarks(items);
          },
          () => {},
        );
      },
      () => {
        if (current) {
          setRedactionSummary(null);
          setRedactionMarks([]);
        }
      },
    );
    return () => {
      current = false;
    };
  }, [doc, pageCount, annotationsApi, annotationSource]);

  const isSigned = signatureReport !== null && signatureReport.signatures.length > 0;
  const redactionAllowed = !isSigned && permissions.modify;
  const canCorrectRecognisedText =
    doc !== undefined &&
    ocrApi?.getRecognisedWords !== undefined &&
    editingApi !== undefined &&
    !isSigned &&
    permissions.modify;
  /** "Edit text" (B7-13, #750) is offered where the main process lists and edits lines. */
  const editTextOffered =
    doc !== undefined && editingApi?.getEditableLines !== undefined && editingApi.prepareTextLine !== undefined;
  const canEditText = editTextOffered && !isSigned && permissions.modify;
  const editTextBlocked = !editTextOffered
    ? undefined
    : isSigned
      ? strings.editText.signedBlocked
      : !permissions.modify
        ? strings.permissions.notAllowed
        : undefined;
  const currentPageRef = useRef(currentPage);
  useEffect(() => {
    currentPageRef.current = currentPage;
  });
  const handleRecognisedPageStatus = useCallback(
    (pageDoc: DocumentId, pageIndex: number, result: RecognisedWordsPage | null) => {
      setRecognisedPageStatus((prev) => {
        const next = new Map(prev?.doc === pageDoc ? prev.statuses : []);
        next.set(pageIndex, result);
        return { doc: pageDoc, statuses: next };
      });
      if (pageIndex === currentPageRef.current - 1) {
        if (result?.status === "unusable") {
          setHint((last) => ({
            text: strings.ocr.correct.unusable[result.reason],
            id: (last?.id ?? 0) + 1,
            done: false,
          }));
        } else if (result === null) {
          setHint((last) => ({
            text: strings.ocr.correct.loadFailed,
            id: (last?.id ?? 0) + 1,
            done: false,
          }));
        }
      }
    },
    [],
  );
  const commitRecognisedWord = useCallback(
    async (pageIndex: number, word: RecognisedWord, text: string): Promise<string | null> => {
      if (!editingApi || doc === undefined || isSigned || !permissions.modify) {
        return strings.ocr.correct.failed;
      }
      try {
        await edits.run(async () => {
          const before = latest?.() ?? { doc, unsaved: document_?.unsaved === true };
          await editingApi.applyEdit(before.doc, {
            kind: "correctRecognisedText",
            page: pageIndex,
            word: word.id,
            expected: word.text,
            text,
          });
          if (latest) await until(() => latest()?.doc !== before.doc);
        });
        return null;
      } catch (error) {
        const code = errorCodeOf(error);
        if (code === "invalidArgument") return strings.ocr.correct.mismatch;
        if (code === "signed") return strings.ocr.correct.unusable.signed;
        if (code === "notAllowed") return strings.ocr.correct.unusable.notAllowed;
        if (code === "limitExceeded") return strings.pages.saveFirst;
        return (code && strings.error.messages[code]) || strings.ocr.correct.failed;
      }
    },
    [editingApi, doc, isSigned, permissions.modify, edits, latest, document_?.unsaved],
  );
  const handleEditableLinesStatus = useCallback(
    (pageDoc: DocumentId, pageIndex: number, result: EditableLinesPage | null) => {
      setEditableLinesStatus((prev) => {
        const next = new Map(prev?.doc === pageDoc ? prev.statuses : []);
        next.set(pageIndex, result);
        return { doc: pageDoc, statuses: next };
      });
      if (pageIndex === currentPageRef.current - 1 && (result === null || result.status === "unusable")) {
        setHint((last) => ({
          text: result === null ? strings.editText.loadFailed : strings.editText.unusable[result.reason],
          id: (last?.id ?? 0) + 1,
          done: false,
        }));
      }
    },
    [],
  );
  // The words of a line are got ready, and put in, in the document as it is now: the line's
  // `expected` text tells the worker if that line is not what was listed any more.
  const prepareLine = useCallback(
    (pageIndex: number, line: EditableLine, text: string, font: FontId | null) => {
      if (!editingApi?.prepareTextLine || doc === undefined) {
        return Promise.reject({ code: "internal", message: "edit text is not offered" });
      }
      return editingApi.prepareTextLine({
        doc: latest?.()?.doc ?? doc,
        page: pageIndex,
        line: line.id,
        expected: line.text,
        text,
        font,
      });
    },
    [editingApi, doc, latest],
  );
  const applyLine = useCallback(
    async (pageIndex: number, line: EditableLine, text: string, model: TextBoxModelId | null) => {
      if (!editingApi || doc === undefined) throw { code: "internal", message: "edit text is not offered" };
      await edits.run(async () => {
        const before = latest?.() ?? { doc, unsaved: document_?.unsaved === true };
        await editingApi.applyEdit(before.doc, {
          kind: "editTextLine",
          page: pageIndex,
          line: line.id,
          expected: line.text,
          text,
          model,
        });
        if (latest) await until(() => latest()?.doc !== before.doc);
      });
    },
    [editingApi, doc, edits, latest, document_?.unsaved],
  );
  const toggleEditText = () => {
    if (!canEditText) return;
    if (editTextMode) {
      setEditTextMode(false);
      setEditingLine(null);
    } else {
      commitActiveTextBox();
      setTool(null);
      setFormEditMode(false);
      setFormPlacingKind(null);
      setSelectedFormField(null);
      setEditTextMode(true);
      setEditingLine(null);
      showHint(strings.editText.modeOn);
    }
  };

  // --- Form Edit Mode (B7-05, #687, ADR 0030) ---
  const hasXfaFinding = findings.some((finding) => finding.kind === "xfa");
  const canEditFormFields =
    doc !== undefined &&
    editingApi !== undefined &&
    formSource !== undefined &&
    permissions.modify &&
    permissions.annotate &&
    !isSigned &&
    !hasXfaFinding;
  const editFormFieldsBlocked =
    doc === undefined
      ? undefined
      : isSigned
        ? strings.forms.editMode.signedBlocked
        : hasXfaFinding
          ? strings.forms.editMode.xfaBlocked
          : !(permissions.modify && permissions.annotate)
            ? strings.forms.editMode.notAllowed
            : undefined;

  const exitFormEditMode = useCallback(() => {
    setFormEditMode(false);
    setFormPlacingKind(null);
    setSelectedFormField(null);
    pendingSelectNewFieldRef.current = null;
  }, []);

  // However the mode ends, its suggestions end with it: they must not be there the next time.
  useEffect(() => {
    if (!formEditMode) closeDetection();
  }, [formEditMode, closeDetection]);

  // What had the keyboard while fields were looked for and chosen is gone afterwards: go on from
  // the button that started it, unless the user is somewhere else by now.
  const detectButtonRef = useRef<HTMLButtonElement>(null);
  const detectionEndedRef = useRef(false);
  const detectionOpen = detection.detecting || reviewingDetected;
  useEffect(() => {
    if (detectionOpen) {
      detectionEndedRef.current = true;
      return;
    }
    // The button cannot take it while the fields are still being added.
    if (!detectionEndedRef.current || formEditBusy) return;
    detectionEndedRef.current = false;
    const focused = document.activeElement;
    if (formEditMode && active && (focused === null || focused === document.body)) {
      detectButtonRef.current?.focus();
    }
  }, [detectionOpen, formEditBusy, formEditMode, active]);

  const handleFormUnusable = useCallback(
    (reason: FormEditUnusable) => {
      exitFormEditMode();
      if (reason === "xfa") {
        setFormXfaDialogOpen(true);
      } else if (reason === "signed") {
        showHint(strings.forms.editMode.signedBlocked);
      } else if (reason === "notAllowed") {
        showHint(strings.forms.editMode.notAllowed);
      } else {
        showHint(strings.forms.editMode.malformedBlocked);
      }
    },
    [exitFormEditMode],
  );

  const handleFormPageLoaded = useCallback(
    (page: number, loadedDoc: DocumentId, result: PageFieldProperties) => {
      if (result.status === "unusable") {
        handleFormUnusable(result.reason);
        return;
      }
      setFormPageFields((prev) => {
        const next = new Map(prev);
        next.set(page, { doc: loadedDoc, fields: result.fields });
        return next;
      });
      const pending = pendingSelectNewFieldRef.current;
      if (pending && pending.page === page) {
        const added = result.fields.find((field) => !pending.previousIds.has(field.id));
        if (added) {
          pendingSelectNewFieldRef.current = null;
          setSelectedFormField({ page, id: added.id });
        }
      }
      setSelectedFormField((current) => {
        if (current && current.page === page && loadedDoc === (latest?.()?.doc ?? doc)) {
          return result.fields.some((field) => field.id === current.id) ? current : null;
        }
        return current;
      });
    },
    [handleFormUnusable, latest, doc],
  );

  const toggleFormEditMode = () => {
    if (!canEditFormFields || !formSource) return;
    if (formEditMode) {
      exitFormEditMode();
      return;
    }
    // Commit any field value currently being typed before switching from fill controls to edit overlays.
    edits.whenSettled(() => {
      commitActiveTextBox();
      setTool(null);
      setEditTextMode(false);
      setEditingLine(null);
      setCorrectRecognisedTextMode(false);
      setEditingRecognisedWord(null);
      setDetailsOpen(false);
      setSignaturesOpen(false);
      setFormPlacingKind(null);
      setSelectedFormField(null);
      setFormInspectorTab("properties");
      setFormEditMode(true);
      const currentDoc = latestDocument()?.doc ?? doc;
      if (currentDoc !== undefined) {
        const pageIndex = Math.max(0, currentPage - 1);
        void formSource.fieldProperties(currentDoc, pageIndex).then(
          (result) => handleFormPageLoaded(pageIndex, currentDoc, result),
          () => {},
        );
      }
    });
  };

  // Sequential queue for structural form edits (AddField, UpdateField, MoveField, DeleteField, SetTabOrder).
  const editFormStructure = useCallback(
    (edit: Edit): Promise<void> => {
      if (!editingApi) return Promise.reject(new Error("cannot edit form fields"));
      setFormEditBusy(true);
      return edits
        .run(async () => {
          const before = latest?.() ?? (state.kind === "open" ? state.document : null);
          if (!before || before.doc === undefined) throw new Error("no document");
          await editingApi.applyEdit(before.doc, edit);
          if (latest) await until(() => latest()?.doc !== before.doc);
        })
        .finally(() => {
          setFormEditBusy(false);
        });
    },
    [editingApi, edits, latest, state],
  );

  const handleAddFormField = useCallback(
    (page: number, kind: NewFieldKind, rect: Rect) => {
      const existing = formPageFields.get(page)?.fields ?? [];
      pendingSelectNewFieldRef.current = {
        page,
        previousIds: new Set(existing.map((f) => f.id)),
      };
      setFormPlacingKind(null);
      void editFormStructure({
        kind: "addField",
        page,
        fieldKind: kind,
        rect,
        properties: defaultNewFieldProperties(kind),
      }).catch((error: unknown) => {
        pendingSelectNewFieldRef.current = null;
        showHint(
          errorCodeOf(error) === "limitExceeded"
            ? strings.pages.saveFirst
            : strings.forms.editMode.errors.addFailed,
        );
      });
    },
    [editFormStructure, formPageFields],
  );

  const handleDetectFields = () => {
    if (!document_) return;
    setFormPlacingKind(null);
    setSelectedFormField(null);
    const pageIndex = Math.max(0, Math.min(currentPage - 1, document_.pages.length - 1));
    void detection.detect(pageIndex).then((outcome) => {
      if (typeof outcome === "object") handleFormUnusable(outcome.unusable);
      else if (outcome === "none" || outcome === "tooComplex" || outcome === "failed") {
        showHint(strings.forms.editMode.detect[outcome]);
      }
    });
  };

  // Everything ticked is one edit, so that one undo takes it back.
  const handleAcceptDetected = () => {
    const edit = detection.review ? addFieldsEdit(detection.review) : null;
    if (!edit) return;
    void editFormStructure(edit).then(detection.close, (error: unknown) => {
      showHint(
        errorCodeOf(error) === "limitExceeded"
          ? strings.pages.saveFirst
          : strings.forms.editMode.detect.addFailed,
      );
    });
  };

  const handlePlaceKindAtCenter = () => {
    if (!formPlacingKind || !document_) return;
    const pageIndex = Math.max(0, Math.min(currentPage - 1, document_.pages.length - 1));
    const pageSize = document_.pages[pageIndex];
    if (!pageSize) return;
    const center = viewRef.current?.visiblePageCenter(pageIndex) ?? {
      x: pageSize.widthPt / 2,
      y: pageSize.heightPt / 2,
    };
    handleAddFormField(pageIndex, formPlacingKind, defaultFieldRectAt(formPlacingKind, center, pageSize));
  };

  const handleMoveFormField = useCallback(
    (field: FieldId, rect: Rect): Promise<void> =>
      editFormStructure({ kind: "moveField", field, rect }).catch((error: unknown) => {
        showHint(
          errorCodeOf(error) === "limitExceeded"
            ? strings.pages.saveFirst
            : strings.forms.editMode.errors.moveFailed,
        );
        throw error;
      }),
    [editFormStructure],
  );

  const handleUpdateFormField = useCallback(
    (field: FieldId, properties: FieldPropertiesPatch): Promise<void> =>
      editFormStructure({ kind: "updateField", field, properties }).catch((error: unknown) => {
        if (errorCodeOf(error) === "limitExceeded") {
          showHint(strings.pages.saveFirst);
        }
        throw error;
      }),
    [editFormStructure],
  );

  const handleDeleteFormField = useCallback(
    (field: FieldId): Promise<void> =>
      editFormStructure({ kind: "deleteField", field })
        .then(() => {
          setSelectedFormField((curr) => (curr?.id === field ? null : curr));
        })
        .catch((error: unknown) => {
          showHint(
            errorCodeOf(error) === "limitExceeded"
              ? strings.pages.saveFirst
              : strings.forms.editMode.errors.deleteFailed,
          );
          throw error;
        }),
    [editFormStructure],
  );

  const handleAddRadioToGroup = useCallback(
    (field: EditableFormField): Promise<void> => {
      if (!selectedFormField || !document_) return Promise.resolve();
      const pageIndex = selectedFormField.page;
      const pageSize = document_.pages[pageIndex];
      if (!pageSize) return Promise.resolve();
      const existing = formPageFields.get(pageIndex)?.fields ?? [];
      pendingSelectNewFieldRef.current = {
        page: pageIndex,
        previousIds: new Set(existing.map((f) => f.id)),
      };
      const rect = nextRadioButtonRect(field.rect, pageSize);
      return editFormStructure({
        kind: "addField",
        page: pageIndex,
        fieldKind: "radio",
        rect,
        properties: defaultNewFieldProperties("radio", { radioGroup: field.group }),
      }).catch((error: unknown) => {
        pendingSelectNewFieldRef.current = null;
        showHint(
          errorCodeOf(error) === "limitExceeded"
            ? strings.pages.saveFirst
            : strings.forms.editMode.errors.addFailed,
        );
        throw error;
      });
    },
    [selectedFormField, document_, formPageFields, editFormStructure],
  );

  const handleReorderTabOrder = useCallback(
    (orderedIds: FieldId[]): Promise<void> => {
      const pageIndex = Math.max(0, currentPage - 1);
      return editFormStructure({ kind: "setTabOrder", page: pageIndex, fields: orderedIds }).catch(
        (error: unknown) => {
          if (errorCodeOf(error) === "limitExceeded") {
            showHint(strings.pages.saveFirst);
          }
          throw error;
        },
      );
    },
    [currentPage, editFormStructure],
  );

  const currentPageEditableFields = formPageFields.get(Math.max(0, currentPage - 1))?.fields ?? [];
  const activeSelectedFormField =
    selectedFormField !== null
      ? (formPageFields.get(selectedFormField.page)?.fields.find((f) => f.id === selectedFormField.id) ?? null)
      : null;
  const activeSelectedPageSize =
    selectedFormField !== null && document_ ? (document_.pages[selectedFormField.page] ?? null) : null;

  const formEditSession: FormEditSession | undefined =
    formEditMode && canEditFormFields
      ? {
          active: true,
          placingKind: formPlacingKind,
          selected: selectedFormField,
          showTabNumbers: formInspectorTab === "tabOrder",
          onSelect: setSelectedFormField,
          onCancelPlacing: () => setFormPlacingKind(null),
          onExitMode: exitFormEditMode,
          onPageLoaded: handleFormPageLoaded,
          onAddField: handleAddFormField,
          onMoveField: (field, rect) => {
            void handleMoveFormField(field, rect).catch(() => {});
          },
          onDeleteField: (field) => {
            void handleDeleteFormField(field).catch(() => {});
          },
          detected: detection.review
            ? { review: detection.review, busy: formEditBusy, onTick: detection.setTicked }
            : undefined,
        }
      : undefined;
  const activeLinesStatus =
    doc !== undefined && editableLinesStatus?.doc === doc
      ? editableLinesStatus.statuses.get(currentPage - 1)
      : undefined;
  const editTextBannerMessage =
    activeLinesStatus === null
      ? strings.editText.loadFailed
      : activeLinesStatus?.status === "unusable"
        ? strings.editText.unusable[activeLinesStatus.reason]
        : activeLinesStatus?.status === "usable" && activeLinesStatus.lines.length === 0
          ? strings.editText.noLines
          : strings.editText.modeOn;
  const editableLinesSession: EditableLinesSession | undefined =
    editTextMode && canEditText && editingApi?.getEditableLines
      ? {
          getLines: editingApi.getEditableLines,
          getFonts: annotationsApi?.getFonts ?? fontsApi?.getFonts,
          onPageStatus: handleEditableLinesStatus,
          prepare: prepareLine,
          apply: applyLine,
          onRefused: (line: EditableLine, reason: EditableLineRefusal) =>
            showHint(strings.editText.refusedLabel(line.text, strings.editText.refusals[reason])),
          editingLine,
          onEditingLineChange: setEditingLine,
          onEditingLineDone: (target: EditingLine) =>
            setEditingLine((current) =>
              current?.page === target.page && current.lineId === target.lineId ? null : current,
            ),
          onRegisterEditor: setLineEditor,
        }
      : undefined;
  const toggleCorrectRecognisedText = () => {
    if (!canCorrectRecognisedText) return;
    if (correctRecognisedTextMode) {
      setCorrectRecognisedTextMode(false);
      setEditingRecognisedWord(null);
    } else {
      commitActiveTextBox();
      setTool(null);
      setCorrectRecognisedTextMode(true);
      setEditingRecognisedWord(null);
      showHint(strings.ocr.correct.modeOn);
    }
  };
  const activeRecognisedStatus =
    doc !== undefined && recognisedPageStatus?.doc === doc
      ? recognisedPageStatus.statuses.get(currentPage - 1)
      : undefined;
  const recognisedBannerMessage =
    activeRecognisedStatus?.status === "unusable"
      ? strings.ocr.correct.unusable[activeRecognisedStatus.reason]
      : activeRecognisedStatus === null
        ? strings.ocr.correct.loadFailed
        : strings.ocr.correct.modeOn;
  const recognisedWordsSession: RecognisedWordsSession | undefined =
    correctRecognisedTextMode && canCorrectRecognisedText && ocrApi?.getRecognisedWords
      ? {
          getWords: ocrApi.getRecognisedWords,
          onPageStatus: handleRecognisedPageStatus,
          onCommitWord: commitRecognisedWord,
          editingWord: editingRecognisedWord,
          onEditingWordChange: setEditingRecognisedWord,
          onRegisterEditor: setRecognisedEditor,
        }
      : undefined;
  const redactionDisabledReason = isSigned
    ? strings.redaction.signedDocument
    : !permissions.modify
      ? strings.redaction.notAllowed
      : undefined;

  const deleteAllRedactions = async () => {
    if (!editingApi || doc === undefined || redactionMarks.length === 0) return;
    for (const item of redactionMarks) {
      await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
        kind: "deleteAnnotation",
        page: item.page,
        annotation: item.annotation.id,
      });
    }
  };

  const deleteRedactionMark = async (page: number, annotationId: AnnotationId) => {
    if (!editingApi || doc === undefined) return;
    await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
      kind: "deleteAnnotation",
      page,
      annotation: annotationId,
    });
  };

  const confirmApplyRedactions = async () => {
    setRedactionConfirmOpen(false);
    setFlattenOpen(false);
    setResetFormTarget(null);
    if (!editingApi || doc === undefined) return;
    try {
      await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
        kind: "applyRedactions",
      });
      showHint(strings.redaction.applied);
    } catch {
      showHint(strings.annotations.failed);
    }
  };

  const markSelectionAsRedaction = async () => {
    if (!viewRef.current || !editingApi || doc === undefined || !redactionAllowed) return;
    const marks = await viewRef.current.highlightMarks();
    if (marks.length === 0) return;
    for (const mark of marks) {
      for (const quad of mark.quads) {
        await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
          kind: "addRedaction",
          page: mark.page,
          rect: rectOfQuad(quad),
        });
      }
    }
  };

  // Each edit gives the document a new id, so every mark goes to the document as it is then.
  // Each found match is added as a single group edit, even if it has only one rect (Issue #330).
  const addRedactionsFromPersonalData = async (matches: PersonalDataMatch[]) => {
    if (!editingApi || doc === undefined || !redactionAllowed) return;
    try {
      for (const match of matches) {
        if (match.rects.length === 0) continue;
        await editingApi.applyEdit(latestDocument()?.doc ?? doc, {
          kind: "addRedactionGroup",
          page: match.page,
          rects: match.rects,
        });
      }
      showHint(strings.redaction.findPersonalDataDialog.markedSuccess(matches.length));
    } catch {
      showHint(strings.redaction.findPersonalDataDialog.markFailed);
    }
  };

  const commandOptions: CommandOptions = {
    document: document_ ? { pageCount, currentPage, zoom, pageLabels: document_.pageLabels } : null,
    sidebarOpen: sidebarOpen && document_ !== null,
    searchOpen,
    theme,
    layoutMode,
    onLayoutModeChange: setLayoutMode,
    continuous,
    onContinuousChange: setContinuous,
    pageInputRef,
    canGoBack: canGoBack(navHistory),
    canGoForward: canGoForward(navHistory),
    onGoBack: goBack,
    onGoForward: goForward,
    onToggleSidebar: () => setSidebarOpen((open) => !open),
    onOpen,
    onGoToPage: jumpPage,
    onHint: showHint,
    onZoomIn: () => setZoom((z) => stepZoom(z, 1, fitPercent)),
    onZoomOut: () => setZoom((z) => stepZoom(z, -1, fitPercent)),
    onZoomChange: setZoom,
    onRotate: (direction) => setRotation((r) => rotate(r, direction)),
    onSearch: () => (searchOpen ? closeSearch() : setSearchOpen(true)),
    readAloudOpen: readAloud.open,
    onReadAloud: document_ && speechApi ? readAloud.toggleBar : undefined,
    onThemeChange: setTheme,
    fullscreen,
    onToggleFullscreen: toggleFullscreen,
    onShowShortcuts: () => setDialog("shortcuts"),
    onShowAbout: () => setDialog("about"),
    onShowSettings: () => setDialog("settings"),
    onSetDefault: () => {
      systemApi?.openDefaultAppsSettings().catch(() => setDialog("setDefaultFailed"));
    },
    onPrint: printable && permissions.print ? print : undefined,
    printBlocked: !permissions.print,
    onDocumentProperties: doc !== undefined ? () => setDialog("properties") : undefined,
    onAccessibilityCheck: doc !== undefined ? () => setDialog("accessibilityCheck") : undefined,
    onSave: savable && document_?.unsaved ? save : undefined,
    onSaveAs: savable ? saveAs : undefined,
    onCreatePdf: createApi ? () => setDialog("create") : undefined,
    onScanCreatePdf: scanApi ? () => setDialog("scan") : undefined,
    onMergePdfs: mergeApi ? () => setDialog("merge") : undefined,
    onUndo: undoable ? () => undo() : undefined,
    onRedo: redoable ? redo : undefined,
    onExport:
      exportable && permissions.copy
        ? () => {
            setExportPreset(null);
            setDialog("export");
          }
        : undefined,
    exportBlocked: exportable && !permissions.copy,
    onExportAnnotations:
      summaryApi && permissions.copy ? () => setDialog("exportAnnotations") : undefined,
    exportAnnotationsBlocked: summaryApi !== undefined && !permissions.copy,
    onExportXfdf:
      exportApi?.exportAnnotationsXfdf && document_?.doc !== undefined && permissions.copy
        ? exportXfdf
        : undefined,
    exportXfdfBlocked:
      exportApi?.exportAnnotationsXfdf !== undefined && !permissions.copy,
    onImportXfdf:
      exportApi?.pickXfdfImport &&
      editingApi !== undefined &&
      document_?.doc !== undefined &&
      permissions.annotate
        ? importXfdf
        : undefined,
    importXfdfBlocked:
      exportApi?.pickXfdfImport !== undefined &&
      editingApi !== undefined &&
      !permissions.annotate,
    onCompareText:
      compareApi !== undefined &&
      doc !== undefined &&
      otherTabs !== undefined &&
      otherTabs.length > 0 &&
      permissions.copy
        ? () => setDialog("compare")
        : undefined,
    compareTextBlocked:
      compareApi === undefined
        ? undefined
        : !permissions.copy
          ? strings.permissions.notAllowed
          : otherTabs === undefined || otherTabs.length === 0
            ? strings.compare.onlyOneTab
            : undefined,
    onCompareVisual:
      doc !== undefined &&
      otherTabs !== undefined &&
      otherTabs.length > 0
        ? () => setDialog("compareVisual")
        : undefined,
    compareVisualBlocked:
      otherTabs === undefined || otherTabs.length === 0
        ? strings.compare.onlyOneTab
        : undefined,
    onPrivacyExport: savable && !document_?.encrypted ? () => setDialog("privacyExport") : undefined,
    privacyExportBlocked: savable && document_?.encrypted === true,
    onSanitizeCopy:
      savable && !document_?.encrypted && !isSigned
        ? () => setDialog("sanitize")
        : undefined,
    sanitizeCopyBlocked:
      !savable
        ? undefined
        : document_?.encrypted
          ? strings.sanitize.encrypted
          : isSigned
            ? strings.sanitize.signatures
            : undefined,
    onPageMarks: savable && !document_?.encrypted ? () => setDialog("pageMarks") : undefined,
    pageMarksBlocked: savable && document_?.encrypted === true,
    onWatermark:
      doc !== undefined && editingApi !== undefined && !isSigned && (permissions?.modify ?? false)
        ? () => setDialog("watermark")
        : undefined,
    watermarkBlocked:
      doc === undefined
        ? undefined
        : isSigned
          ? strings.documentWatermark.signedDocument
          : permissions && !permissions.modify
            ? strings.permissions.notAllowed
            : undefined,
    onEncryptCopy: savable && !document_?.encrypted && !isSigned ? () => setDialog("encrypt") : undefined,
    onDecryptCopy:
      savable && document_?.encrypted && !isSigned ? () => setDialog("decrypt") : undefined,
    onBatch: openBatch,
    onSearchAll: textIndex?.openSearchAll,
    encryptCopyBlocked: !savable
      ? undefined
      : document_?.encrypted
        ? strings.encryption.encrypted
        : isSigned
          ? strings.encryption.signedBlocked
          : undefined,
    decryptCopyBlocked:
      !savable
        ? undefined
        : !document_?.encrypted
          ? strings.decryption.unencryptedBlocked
          : isSigned
            ? strings.decryption.signedBlocked
            : undefined,
    onForgetPassword: document_?.passwordRemembered ? forgetPassword : undefined,
    onCompressImages:
      savable && !document_?.encrypted && !isSigned ? () => setDialog("compress") : undefined,
    compressImagesBlocked: !savable
      ? undefined
      : document_?.encrypted
        ? strings.compress.encrypted
        : isSigned
          ? strings.compress.signedBlocked
          : undefined,
    onSign: signingApi && doc !== undefined && !document_?.encrypted ? () => setDialog("sign") : undefined,
    signBlocked: signingApi !== undefined && doc !== undefined && document_?.encrypted === true,
    ocr: ocrView.menu,
    onSearchableCopy: savable && ocrApi ? () => setDialog("searchableCopy") : undefined,
    onCorrectRecognisedText: canCorrectRecognisedText ? toggleCorrectRecognisedText : undefined,
    correctRecognisedTextBlocked:
      doc === undefined
        ? undefined
        : isSigned
          ? strings.ocr.correct.signedBlocked
          : !permissions.modify
            ? strings.permissions.notAllowed
            : undefined,
    onEditPageText: canEditText ? toggleEditText : undefined,
    editPageTextActive: editTextMode && canEditText,
    editPageTextBlocked: editTextBlocked,
    onEditFormFields: canEditFormFields ? toggleFormEditMode : undefined,
    editFormFieldsActive: formEditMode && canEditFormFields,
    editFormFieldsBlocked: editFormFieldsBlocked,
    flatten:
      document_?.hasForm && editingApi !== undefined
        ? { onClick: fillForms ? () => setFlattenOpen(true) : undefined }
        : undefined,
    onResetForm:
      document_?.hasForm && fillForms && formSource ? () => void openResetForm() : undefined,
    resetFormBlocked:
      doc === undefined
        ? undefined
        : !document_?.hasForm
          ? strings.forms.resetNoForm
          : !permissions.fillForms
            ? strings.permissions.notAllowed
            : undefined,
    onExportFormData:
      exportApi?.exportFormData &&
      doc !== undefined &&
      document_?.hasForm &&
      permissions.copy &&
      noExportableFieldsDoc !== doc
        ? exportFormData
        : undefined,
    exportFormDataBlocked:
      doc === undefined || exportApi?.exportFormData === undefined
        ? undefined
        : !document_?.hasForm
          ? strings.forms.resetNoForm
          : !permissions.copy
            ? strings.permissions.notAllowed
            : noExportableFieldsDoc === doc
              ? strings.forms.exportNoFields
              : undefined,
    onImportFormData:
      exportApi?.pickFormDataImport &&
      editingApi !== undefined &&
      doc !== undefined &&
      document_?.hasForm &&
      permissions.fillForms
        ? importFormData
        : undefined,
    importFormDataBlocked:
      doc === undefined || exportApi?.pickFormDataImport === undefined
        ? undefined
        : !document_?.hasForm
          ? strings.forms.resetNoForm
          : !permissions.fillForms
            ? strings.permissions.notAllowed
            : undefined,
    sensitive:
      sensitiveApi && doc !== undefined
        ? { marked: document_?.sensitive === true, onClick: () => setDialog("sensitive") }
        : undefined,
    recording:
      recording && document_?.sensitive !== true
        ? { recorded, onChange: setRecording }
        : undefined,
    onInsertFrom: editingApi?.pickPagesSource ? insertFrom : undefined,
    onInsertFromScanner: scanApi && editingApi ? insertFromScanner : undefined,
    insertFromBlocked: !(permissions.assemble || permissions.modify),
    onReplacePages: editingApi?.pickPagesSource ? replacePages : undefined,
    onClose,
    onCopy: () => !hasPageSelection() && copySelection(),
    onFindNext: () => findAgain(1),
    onFindPrevious: () => findAgain(-1),
    onFitPage: () => setZoom("fitPage"),
    onActualSize: () => setZoom(100),
    onFitWidth: () => setZoom("fitWidth"),
    onFirstPage: () => goToPage(1),
    onLastPage: () => goToPage(pageCount),
    onPresentation: () => startPresentation(false),
    onPresentationCurrent: () => startPresentation(true),
    onNextRegion: () => focusRegion(shellRef.current, 1),
    onPreviousRegion: () => focusRegion(shellRef.current, -1),
  };

  const allCommands = createCommands(commandOptions);

  return (
    <TooltipProvider>
      <div ref={shellRef} className="flex h-full flex-col bg-background text-foreground">
        <Toolbar
          {...commandOptions}
          commands={allCommands}
          highlight={
            editingApi !== undefined && doc !== undefined
              ? {
                  color: annotations.color,
                  onClick: annotations.enabled && textSelected ? () => annotations.highlight() : undefined,
                }
              : undefined
          }
          underline={
            editingApi !== undefined && doc !== undefined
              ? {
                  color: annotations.markColor("underline"),
                  onClick:
                    annotations.enabled && textSelected
                      ? () => annotations.highlight(undefined, "underline")
                      : undefined,
                }
              : undefined
          }
          strikeOut={
            editingApi !== undefined && doc !== undefined
              ? {
                  color: annotations.markColor("strikeOut"),
                  onClick:
                    annotations.enabled && textSelected
                      ? () => annotations.highlight(undefined, "strikeOut")
                      : undefined,
                }
              : undefined
          }
          squiggly={
            editingApi !== undefined && doc !== undefined
              ? {
                  color: annotations.markColor("squiggly"),
                  onClick:
                    annotations.enabled && textSelected
                      ? () => annotations.highlight(undefined, "squiggly")
                      : undefined,
                }
              : undefined
          }
          pen={
            editingApi !== undefined && doc !== undefined
              ? {
                  active: toolOn?.kind === "pen",
                  color: ink.color,
                  width: ink.width,
                  onToggle: annotations.enabled ? togglePen : undefined,
                  onColor: (color) => inkStyle({ color }),
                  onWidth: (width) => inkStyle({ width }),
                }
              : undefined
          }
          shape={
            editingApi !== undefined && doc !== undefined
              ? {
                  active: toolOn?.kind === "shape",
                  kind: shapeStyle.kind,
                  color: shapeStyle.color,
                  width: shapeStyle.width,
                  cloudy: shapeStyle.cloudy,
                  onToggle: annotations.enabled ? toggleShape : undefined,
                  onKind: changeShapeKind,
                  onColor: changeShapeColor,
                  onWidth: changeShapeWidth,
                  onCloudy: changeShapeCloudy,
                }
              : undefined
          }
          textBox={
            editingApi !== undefined && doc !== undefined && annotationsApi?.prepareTextBox
              ? { active: toolOn?.kind === "textBox", onToggle: annotations.textBoxes ? toggleTextBox : undefined }
              : undefined
          }
          link={
            editingApi !== undefined && doc !== undefined
              ? {
                  active: toolOn?.kind === "link",
                  onToggle: permissions.annotate ? toggleLink : undefined,
                }
              : undefined
          }
          redact={
            editingApi !== undefined && doc !== undefined
              ? {
                  active: toolOn?.kind === "redaction",
                  onToggle: redactionAllowed ? toggleRedaction : undefined,
                  disabledReason: redactionDisabledReason,
                }
              : undefined
          }
          stamp={
            editingApi !== undefined && doc !== undefined
              ? {
                  active:
                    toolOn?.kind === "stamp"
                      ? toolOn.stamp
                      : toolOn?.kind === "symbol"
                        ? toolOn.symbol
                        : toolOn?.kind === "picture"
                          ? "picture"
                          : null,
                  onChoose: annotations.enabled ? chooseStamp : undefined,
                  onChooseSymbol: annotations.enabled ? chooseSymbol : undefined,
                  onPick: annotations.enabled && annotationsApi?.pickStampImage ? choosePicture : undefined,
                  onSignature: annotations.enabled && signaturesApi ? () => setDialog("signatures") : undefined,
                }
              : undefined
          }
          onMoreMenuOpen={askRecording}
        />
        <div className="relative flex min-h-0 flex-1">
          {sidebarOpen && document_ && (
            <Sidebar
              // One per opened file: an edit (B2-05) keeps the tab shown and the pages selected.
              key={document_.session ?? document_.doc ?? document_.displayName}
              outline={outline ?? document_.outline ?? { status: "none" }}
              pages={document_.pages}
              pageLabels={document_.pageLabels}
              doc={document_.doc}
              renderer={renderer}
              currentPage={currentPage}
              onJumpToPage={jumpPage}
              onOpenLink={openOutlineLink}
              pageEditing={pageEditing}
              outlineEditing={outlineEditing}
              savePages={savePages}
              sensitive={document_.sensitive === true}
              isSensitive={document_.sensitive === true}
              redaction={{
                marks: redactionMarks,
                summary: redactionSummary,
                allowed: redactionAllowed,
                disabledReason: redactionDisabledReason,
                signed: isSigned,
                onJumpToPage: jumpPage,
                onDeleteAll: deleteAllRedactions,
                onDeleteMark: deleteRedactionMark,
                onApply: () => setRedactionConfirmOpen(true),
                onOpenFindPersonalData: () => setFindPersonalDataOpen(true),
              }}
              onJumpToAnnotation={jumpToAnnotation}
              annotationsAllowed={permissions.annotate}
              onAnnotationEdit={annotations.edit}
              annotationRefreshKey={authorName}
              active={active}
              layers={layers}
              renderVersion={layerRevision}
              activeTab={sidebarTab}
              onTabChange={setSidebarTab}
            />
          )}
          <div className="flex min-w-0 flex-1 flex-col">
            {recoveryShown && recovery !== "none" && (
              <RecoveryBanner
                recovery={recovery}
                busy={recoveryBusy}
                onRestore={() => answerRecovery(true)}
                onDiscard={() => answerRecovery(false)}
                onLater={() => {
                  setRecoveryDismissed(true);
                  canvasRef.current?.focus();
                }}
              />
            )}
            {document_?.passwordRecalled && !recalledDismissed && forgetPassword && (
              <RecalledBanner
                onForget={() => {
                  forgetPassword();
                  // The notice goes with the password: the page keeps the focus.
                  canvasRef.current?.focus();
                }}
                onDismiss={() => {
                  setRecalledDismissed(true);
                  canvasRef.current?.focus();
                }}
              />
            )}
            {signaturesShown && (
              <SignatureBanner
                report={signatureReport}
                detailsOpen={signaturesOpen}
                detailsId={signaturesId}
                detailsButtonRef={signaturesButtonRef}
                onToggleDetails={() => {
                  setDetailsOpen(false);
                  setSignaturesOpen((open) => !open);
                }}
                onDismiss={() => {
                  setSignaturesDismissed(true);
                  setSignaturesOpen(false);
                  canvasRef.current?.focus();
                }}
              />
            )}
            {bannerShown && (
              <SecurityBanner
                findings={findings}
                scanComplete={scanComplete}
                formScripts={formScripts.view}
                detailsOpen={detailsOpen}
                detailsId={detailsId}
                detailsButtonRef={detailsButtonRef}
                onToggleDetails={() => {
                  setSignaturesOpen(false);
                  setDetailsOpen((open) => !open);
                }}
                onDismiss={() => {
                  setBannerDismissed((said) => [...said, bannerSays]);
                  setDetailsOpen(false);
                  canvasRef.current?.focus();
                }}
              />
            )}
            {document_ && (
              <FormScriptsBar
                view={formScripts.view}
                onResize={(by) => {
                  // The page stays where it is on the screen: the user may be about to click on it.
                  if (canvasRef.current) canvasRef.current.scrollTop += by;
                }}
                onTurnOn={() => {
                  formScripts.turnOn();
                  returnToForm();
                }}
                onKeepOff={() => {
                  formScripts.turnOff();
                  returnToForm();
                }}
                onDismiss={() => {
                  formScripts.dismissNotice();
                  returnToForm();
                }}
              />
            )}
            {document_ && (document_.hiddenLayerCount ?? 0) > 0 && !layersBannerDismissed && (
              <LayersBanner
                hiddenCount={document_.hiddenLayerCount ?? 0}
                truncated={document_.hiddenLayersTruncated === true}
                onOpenLayers={openLayersTab}
                onDismiss={() => {
                  setLayersBannerDismissed(true);
                  canvasRef.current?.focus();
                }}
              />
            )}
            <div className="relative flex min-h-0 flex-1 flex-col">
              {document_ && correctRecognisedTextMode && canCorrectRecognisedText && (
                <div
                  role="region"
                  aria-label={strings.ocr.correct.modeLabel}
                  className="flex shrink-0 items-center justify-between gap-2 border-b bg-amber-500/10 px-3 py-1.5 text-xs text-foreground"
                >
                  <span>{recognisedBannerMessage}</span>
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    onClick={() => {
                      setCorrectRecognisedTextMode(false);
                      setEditingRecognisedWord(null);
                    }}
                  >
                    {strings.ocr.correct.exitMode}
                  </Button>
                </div>
              )}
              {document_ && editTextMode && canEditText && (
                <div
                  role="region"
                  aria-label={strings.editText.modeLabel}
                  data-edit-text-band=""
                  className="flex shrink-0 items-center justify-between gap-2 border-b bg-sky-500/10 px-3 py-1.5 text-xs text-foreground"
                >
                  <span>{editTextBannerMessage}</span>
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    onClick={() => {
                      setEditTextMode(false);
                      setEditingLine(null);
                    }}
                  >
                    {strings.editText.exitMode}
                  </Button>
                </div>
              )}
              {document_ && formEditMode && canEditFormFields && (
                <div
                  role="region"
                  aria-label={strings.forms.editMode.modeLabel}
                  data-form-edit-band=""
                  className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b bg-sky-500/10 px-3 py-1.5 text-xs text-foreground"
                >
                  <div
                    role="group"
                    aria-label={strings.forms.editMode.addKindsLabel}
                    className="flex flex-wrap items-center gap-1"
                  >
                    {NEW_FIELD_KINDS.map((kind) => (
                      <Button
                        key={kind}
                        type="button"
                        size="xs"
                        data-form-kind={kind}
                        variant={formPlacingKind === kind ? "default" : "outline"}
                        aria-pressed={formPlacingKind === kind}
                        disabled={formEditBusy || detection.review !== null}
                        onClick={() => setFormPlacingKind((prev) => (prev === kind ? null : kind))}
                      >
                        {strings.forms.editMode.kinds[kind]}
                      </Button>
                    ))}
                    <Button
                      type="button"
                      size="xs"
                      variant="secondary"
                      data-form-place-center=""
                      disabled={formEditBusy || formPlacingKind === null}
                      onClick={handlePlaceKindAtCenter}
                    >
                      {strings.forms.editMode.placeAtCenter}
                    </Button>
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      ref={detectButtonRef}
                      data-form-detect=""
                      disabled={formEditBusy || detection.detecting || detection.review !== null}
                      onClick={handleDetectFields}
                    >
                      {detection.detecting
                        ? strings.forms.editMode.detect.working
                        : strings.forms.editMode.detect.button}
                    </Button>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="hidden text-muted-foreground xl:inline">
                      {formPlacingKind
                        ? strings.forms.editMode.placingHint(strings.forms.editMode.kinds[formPlacingKind])
                        : strings.forms.editMode.idleHint}
                    </span>
                    <Button
                      type="button"
                      size="xs"
                      variant="ghost"
                      onClick={exitFormEditMode}
                    >
                      {strings.forms.editMode.exitMode}
                    </Button>
                  </div>
                </div>
              )}
              <div
                aria-hidden="true"
                data-drop-indicator
                className={cn(
                  "pointer-events-none absolute inset-1.5 z-40 rounded-lg border-2 border-dashed border-primary transition-[scale,opacity] duration-200 ease-out",
                  dropActive ? "scale-100 opacity-100" : "scale-[0.98] opacity-0",
                )}
              />
              <main
                ref={canvasRef}
              onFocusCapture={({ target }) => {
                if (target instanceof HTMLElement && target.closest("[data-page-fields]")) lastFieldRef.current = target;
              }}
              aria-label={strings.canvas.label}
              data-region="canvas"
              data-drop-active={dropActive || undefined}
              // In the Tab order after the sidebar (docs/ux/screen-map.md), which also lets the
              // keyboard scroll the page area when nothing in it can be focused.
              tabIndex={0}
              // The scroll bar's space is always kept: otherwise a fitted page just taller than the
              // canvas makes the scroll bar appear, which narrows the canvas, which shrinks the page,
              // which hides the scroll bar again, forever (#46).
              className="relative min-h-0 flex-1 overflow-auto bg-muted outline-none [scrollbar-gutter:stable] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-solid focus-visible:outline-primary"
              onPointerDown={() => {
                // A floating sidebar closes when the user goes back to the page.
                if (sidebarOpen && isNarrowWindow()) setSidebarOpen(false);
              }}
            >
              {state.kind === "empty" && (
                <EmptyState
                  onOpen={onOpen}
                  onCreate={createApi ? () => setDialog("create") : undefined}
                  onScan={scanApi ? () => setDialog("scan") : undefined}
                  onMerge={mergeApi ? () => setDialog("merge") : undefined}
                  onSearchAll={textIndexOn ? textIndex?.openSearchAll : undefined}
                  recent={recentApi}
                />
              )}
              {state.kind === "loading" && (
                <LoadingState displayName={state.displayName} delayMs={loadingDelayMs} />
              )}
              {state.kind === "password" && (
                <PasswordState
                  displayName={state.displayName}
                  wrong={state.wrong}
                  canRemember={state.canRemember}
                  rememberedFailed={state.rememberedFailed}
                  valuesWaiting={formScripts.valuesWaiting}
                  remember={rememberPassword}
                  onRememberChange={setRememberPassword}
                  onUnlock={(password, remember) => onUnlock?.(password, remember)}
                  onCancel={() => onClose?.()}
                />
              )}
              {state.kind === "error" && (
                <ErrorState code={state.code} displayName={state.displayName} onOpen={onOpen} onRetry={onRetry} />
              )}
              {document_ && (
                // Right-clicking the document shows the app's own menu, not the WebView's.
                <ContextMenu>
                  <ContextMenuTrigger
                    className="min-h-full"
                    onContextMenu={(event) => annotations.contextMenuAt(event.clientX, event.clientY)}
                  >
                    <DocumentView
                      ref={viewRef}
                      pages={document_.pages}
                      zoom={zoom}
                      rotation={rotation}
                      layoutMode={layoutMode}
                      continuous={continuous}
                      scrollContainer={canvasRef}
                      active={active}
                      doc={document_.doc}
                      renderer={renderer}
                      renderVersion={layerRevision}
                      onCurrentPageChange={setCurrentPage}
                      onEffectiveZoomChange={setFitPercent}
                      onZoomStep={(direction) => setZoom((z) => stepZoom(z, direction, fitPercent))}
                      highlights={searchOpen && hits.length > 0 ? { hits, current } : undefined}
                      spokenHighlight={readAloud.spokenHighlight}
                      links={linkSource}
                      onLinkHover={setLinkHover}
                      onLinkActivate={(link) => activateLink(link)}
                      text={textSource}
                      onSelectionChange={(selected) => {
                        setTextSelected(selected);
                      }}
                      onNoText={ocrView.noText}
                      textVersions={ocrView.textVersions}
                      onRecognised={ocrView.onRecognised}
                      annotations={annotationSource}
                      annotationsApi={annotationsApi}
                      onAnnotationEdit={annotations.edit}
                      onEditNote={annotations.editNote}
                      onOpenReplies={annotations.openReplies}
                      onEditTextBox={annotations.editTextBox}
                      onNewTextBox={annotations.newTextBox}
                      inlineTextBox={inlineTextBoxSession}
                      recognisedWords={recognisedWordsSession}
                      editableLines={editableLinesSession}
                      onAnnotationProblem={showHint}
                      onNewLink={(page, rect) => setLinkEditDialogState({ mode: "add", page, rect })}
                      onEditLink={(link) => setLinkEditDialogState({ mode: "edit", link })}
                      onDeleteLink={deleteLinkDirectly}
                      tool={toolOn ?? undefined}
                      onToolDone={() => setTool(null)}
                      formEdit={formEditSession}
                      forms={formSource}
                      session={document_.session}
                      latest={latest}
                      onFieldEdit={fillForms ? fillField : undefined}
                      fieldScripts={formScripts.fieldScripts}
                      onFieldScript={() => showHint(strings.forms.scriptNotRun)}
                      passwordFieldValues={passwordFieldValues}
                      passwordFieldsCleared={passwordFieldsCleared}
                      onPasswordFieldChange={setPasswordFieldValue}
                      onFieldPassword={() => showHint(strings.forms.passwordNotSaved)}
                    />
                  </ContextMenuTrigger>
                  <ContextMenuContent>
                    <ContextMenuItem disabled={!textSelected || !permissions.copy} onClick={() => copySelection()}>
                      {strings.text.copy}
                      <ContextMenuShortcut>{permissions.copy ? "Ctrl+C" : strings.permissions.notAllowed}</ContextMenuShortcut>
                    </ContextMenuItem>
                    {editingApi !== undefined && (
                      <>
                        <ContextMenuSeparator />
                        <ContextMenuSub>
                          <ContextMenuSubTrigger disabled={!textSelected || !annotations.enabled}>
                            {strings.annotations.highlight}
                          </ContextMenuSubTrigger>
                          <ContextMenuSubContent>
                            {HIGHLIGHT_COLORS.map((color) => (
                              <ContextMenuItem key={color} onClick={() => annotations.highlight(color)}>
                                <span
                                  aria-hidden
                                  className="size-3 rounded-full border border-black/20"
                                  style={{ backgroundColor: SWATCH[color] }}
                                />
                                {strings.annotations.colors[color]}
                              </ContextMenuItem>
                            ))}
                          </ContextMenuSubContent>
                        </ContextMenuSub>
                        <ContextMenuSub>
                          <ContextMenuSubTrigger disabled={!textSelected || !annotations.enabled}>
                            {strings.annotations.underline}
                          </ContextMenuSubTrigger>
                          <ContextMenuSubContent>
                            {HIGHLIGHT_COLORS.map((color) => (
                              <ContextMenuItem key={color} onClick={() => annotations.highlight(color, "underline")}>
                                <span
                                  aria-hidden
                                  className="size-3 rounded-full border border-black/20"
                                  style={{ backgroundColor: SWATCH[color] }}
                                />
                                {strings.annotations.colors[color]}
                              </ContextMenuItem>
                            ))}
                          </ContextMenuSubContent>
                        </ContextMenuSub>
                        <ContextMenuSub>
                          <ContextMenuSubTrigger disabled={!textSelected || !annotations.enabled}>
                            {strings.annotations.strikeOut}
                          </ContextMenuSubTrigger>
                          <ContextMenuSubContent>
                            {HIGHLIGHT_COLORS.map((color) => (
                              <ContextMenuItem key={color} onClick={() => annotations.highlight(color, "strikeOut")}>
                                <span
                                  aria-hidden
                                  className="size-3 rounded-full border border-black/20"
                                  style={{ backgroundColor: SWATCH[color] }}
                                />
                                {strings.annotations.colors[color]}
                              </ContextMenuItem>
                            ))}
                          </ContextMenuSubContent>
                        </ContextMenuSub>
                        <ContextMenuSub>
                          <ContextMenuSubTrigger disabled={!textSelected || !annotations.enabled}>
                            {strings.annotations.squiggly}
                          </ContextMenuSubTrigger>
                          <ContextMenuSubContent>
                            {HIGHLIGHT_COLORS.map((color) => (
                              <ContextMenuItem key={color} onClick={() => annotations.highlight(color, "squiggly")}>
                                <span
                                  aria-hidden
                                  className="size-3 rounded-full border border-black/20"
                                  style={{ backgroundColor: SWATCH[color] }}
                                />
                                {strings.annotations.colors[color]}
                              </ContextMenuItem>
                            ))}
                          </ContextMenuSubContent>
                        </ContextMenuSub>
                        <ContextMenuItem disabled={!annotations.enabled} onClick={() => annotations.newNote()}>
                          {strings.annotations.addNote}
                          {!permissions.annotate && (
                            <ContextMenuShortcut>{strings.permissions.notAllowed}</ContextMenuShortcut>
                          )}
                        </ContextMenuItem>
                        {annotationsApi?.prepareTextBox && (
                          <ContextMenuItem disabled={!annotations.textBoxes} onClick={() => annotations.newTextBoxAtMenu()}>
                            {strings.annotations.addTextBox}
                            {!permissions.annotate && (
                              <ContextMenuShortcut>{strings.permissions.notAllowed}</ContextMenuShortcut>
                            )}
                          </ContextMenuItem>
                        )}
                        <ContextMenuItem
                          disabled={!textSelected || !redactionAllowed}
                          onClick={() => void markSelectionAsRedaction()}
                        >
                          {strings.redaction.markSelection}
                          {!redactionAllowed && (
                            <ContextMenuShortcut>{redactionDisabledReason}</ContextMenuShortcut>
                          )}
                        </ContextMenuItem>
                        <ContextMenuItem
                          disabled={!textSelected || !permissions.annotate}
                          onClick={() => void addLinkFromSelection()}
                        >
                          {strings.links.addLink}
                          {!permissions.annotate && (
                            <ContextMenuShortcut>
                              {strings.permissions.notAllowed}
                            </ContextMenuShortcut>
                          )}
                        </ContextMenuItem>
                      </>
                    )}
                  </ContextMenuContent>
                </ContextMenu>
              )}
            </main>
            {document_ && searchOpen && (
              <div className="pointer-events-none absolute inset-x-0 top-0 *:pointer-events-auto">
                <SearchBar
                  search={search}
                  pageCount={pageCount}
                  pageLabels={document_.pageLabels}
                  inputRef={searchInputRef}
                  onClose={closeSearch}
                />
              </div>
            )}
            {document_ && speechApi && readAloud.open && (
              <div
                className={cn(
                  "pointer-events-none absolute right-4 z-10 *:pointer-events-auto",
                  searchOpen ? "top-16" : "top-2",
                )}
              >
                <ReadAloudBar controller={readAloud} onClose={closeReadAloud} />
              </div>
            )}
            </div>
          </div>
          {bannerShown && detailsOpen && (
            <SecurityDetails
              id={detailsId}
              findings={findings}
              scanComplete={scanComplete}
              formScripts={scriptsStatus === "stopped" ? "stopped" : scriptsKind !== null ? "available" : undefined}
              addresses={document_?.remoteAddresses}
              onOpenAddress={linksApi && document_?.doc !== undefined ? openRemoteAddress : undefined}
              hiddenLayerCount={document_?.hiddenLayerCount ?? 0}
              hiddenLayersTruncated={document_?.hiddenLayersTruncated === true}
              onOpenLayers={openLayersTab}
              onClose={closeDetails}
            />
          )}
          {signaturesShown && signaturesOpen && (
            <SignatureDetails id={signaturesId} report={signatureReport} onClose={closeSignatures} />
          )}
          {document_ && formEditMode && canEditFormFields && detection.review && (
            <DetectedFieldsPanel
              review={detection.review}
              busy={formEditBusy}
              onTick={detection.setTicked}
              onAccept={handleAcceptDetected}
              onCancel={detection.close}
            />
          )}
          {document_ && formEditMode && canEditFormFields && !detection.review && (
            <FieldPropertiesPanel
              activeTab={formInspectorTab}
              onTabChange={setFormInspectorTab}
              currentPage={currentPage}
              pageFields={currentPageEditableFields}
              selectedField={activeSelectedFormField}
              selectedPageSize={activeSelectedPageSize}
              busy={formEditBusy}
              onSelectField={(id) =>
                setSelectedFormField({ page: Math.max(0, currentPage - 1), id })
              }
              onUpdateField={handleUpdateFormField}
              onMoveField={handleMoveFormField}
              onDeleteField={handleDeleteFormField}
              onAddRadioToGroup={handleAddRadioToGroup}
              onReorderTabOrder={handleReorderTabOrder}
              onAlreadySorted={() => showHint(strings.forms.editMode.tabOrderPanel.alreadySorted)}
              onClose={exitFormEditMode}
            />
          )}
        </div>
        <StatusBar
          document={document_ ? { displayName: document_.displayName, currentPage, pageCount, zoom } : null}
          hoverTarget={linkHover ?? undefined}
          hint={hint?.text}
          hintDone={hint?.done}
          restriction={document_ ? restrictionSummary(permissions) : null}
          ocr={ocrView.status}
          ocrNote={ocrView.note}
          sensitive={document_?.sensitive === true}
          capture={captureProtection}
          formScripts={document_ && formScriptsEntry}
        />
        {presentation !== null && document_ !== null && renderer !== undefined && (
          <PresentationMode
            doc={document_.doc}
            pages={document_.pages}
            rotation={rotation}
            page={presentation.page}
            renderer={renderer}
            links={linkSource}
            onPageChange={(nextPage) => setPresentation({ page: nextPage })}
            onClose={closePresentation}
            onLinkActivate={activateLink}
          />
        )}
      </div>
      {linkDialog?.kind === "confirm" && (
        <LinkConfirmDialog
          key={linkDialog.key}
          preview={linkDialog.preview}
          onOpen={linkDialog.open}
          onClose={() => setLinkDialog(null)}
          copyText={copyText}
        />
      )}
      {linkDialog?.kind === "blocked" && (
        <BlockedLinkDialog
          action={linkDialog.action}
          content={linkDialog.content}
          onClose={() => setLinkDialog(null)}
          copyText={copyText}
        />
      )}
      {flattenOpen && <FlattenDialog onConfirm={flatten} onCancel={() => setFlattenOpen(false)} />}
      <FormEditBlockedDialog open={formXfaDialogOpen} onClose={() => setFormXfaDialogOpen(false)} />
      {resetFormTarget !== null && (
        <ResetFormDialog
          count={resetFormTarget.count}
          onConfirm={resetForm}
          onCancel={() => setResetFormTarget(null)}
        />
      )}
      <RedactionConfirmDialog
        open={redactionConfirmOpen}
        summary={redactionSummary}
        onConfirm={() => void confirmApplyRedactions()}
        onCancel={() => setRedactionConfirmOpen(false)}
      />
      {/* Mounted only while open: results found before an edit could point at moved pages. */}
      {findPersonalDataOpen && (
        <FindPersonalDataDialog
          open
          onOpenChange={setFindPersonalDataOpen}
          doc={doc}
          annotationsApi={annotationsApi}
          onAddRedactions={addRedactionsFromPersonalData}
          onJumpToPage={jumpPage}
        />
      )}
      {annotations.note && (
        <NoteDialog
          initial={annotations.note.kind === "edit" ? (annotations.note.annotation.text ?? "") : null}
          annotation={annotations.note.kind === "add" ? undefined : annotations.note.annotation}
          mode={annotations.note.kind}
          doc={doc}
          page={annotations.note.page}
          source={annotationSource}
          allowed={annotations.enabled}
          onSave={annotations.saveNote}
          onAddReply={annotations.addReply}
          onEditReply={annotations.editReply}
          onDeleteReply={annotations.deleteReply}
          onCancel={annotations.closeNote}
        />
      )}
      <SourcePasswordDialog
        open={sourcePassword !== null}
        wrong={sourcePassword?.wrong ?? false}
        onSubmit={(password) => sourcePassword?.answer(password)}
        onCancel={() => sourcePassword?.answer(null)}
      />
      <SourceLayersDialog
        open={sourceLayersConfirm !== null}
        onConfirm={() => sourceLayersConfirm?.answer(true)}
        onCancel={() => sourceLayersConfirm?.answer(false)}
      />
      {replacePagesState && (
        <ReplacePagesDialog
          open={true}
          onOpenChange={(open) => {
            if (!open) {
              replacePagesState.answer(null);
              setReplacePagesState(null);
            }
          }}
          first={replacePagesState.first}
          count={replacePagesState.count}
          sourcePages={replacePagesState.source.pages}
          docPages={pageCount}
          hasLayers={replacePagesState.source.hasLayers}
          onReplace={(from, to) => {
            replacePagesState.answer({ from, to });
            setReplacePagesState(null);
          }}
          onCancel={() => {
            replacePagesState.answer(null);
            setReplacePagesState(null);
          }}
        />
      )}
      <UndoPasswordDialog
        open={undoPassword !== null}
        wrong={undoPassword?.wrong ?? false}
        onUndo={undo}
        onCancel={() => setUndoPassword(null)}
      />
      <SaveFailedDialog
        failure={saveFailed}
        onSaveAs={savable && saveAsHelps(saveFailed) ? saveAs : undefined}
        onClose={() => setSaveFailed(null)}
      />
      <ShortcutsDialog open={dialog === "shortcuts"} onOpenChange={(open) => setDialog(open ? "shortcuts" : null)} />
      <CommandPalette
        open={dialog === "commandPalette"}
        onOpenChange={(open) => setDialog(open ? "commandPalette" : null)}
        commands={allCommands}
      />
      <SetDefaultFailedDialog
        open={dialog === "setDefaultFailed"}
        onOpenChange={(open) => setDialog(open ? "setDefaultFailed" : null)}
      />
      {printable && (
        <PrintDialog
          open={dialog === "print"}
          onOpenChange={(open) => setDialog(open ? "print" : null)}
          pageCount={pageCount}
          currentPage={currentPage}
          prepare={(pages, onProgress, signal) =>
            renderForPrint({
              renderer,
              doc: document_.doc!,
              pages,
              sizes: document_.pages,
              onProgress,
              signal,
              dpi: permissions.printHighQuality ? PRINT_DPI : LOW_RES_PRINT_DPI,
            })
          }
          onReady={setPrintJob}
          lowResolutionDpi={permissions.printHighQuality ? undefined : LOW_RES_PRINT_DPI}
        />
      )}
      {createApi && (
        <CreatePdfDialog
          open={dialog === "create"}
          onOpenChange={(open) => setDialog(open ? "create" : null)}
          api={createApi}
          onFinished={showHint}
        />
      )}
      {scanApi && (
        <ScanDialog
          open={dialog === "scan" || scanInsert !== null}
          mode={
            scanInsert && editingApi
              ? {
                  kind: "insert",
                  doc: scanInsert.doc,
                  onInsert: async (source) => {
                    const edit: Edit = { kind: "insertPages", at: scanInsert.at, source: source.source };
                    await editingApi.applyEdit(scanInsert.doc, edit);
                    setNavHistory((prev) => adjustHistoryForEdit(prev, edit, pageCount, source.pages));
                    const { resolve } = scanInsert;
                    setScanInsert(null);
                    resolve(source.pages);
                  },
                }
              : { kind: "create" }
          }
          onOpenChange={(open) => {
            if (!open) {
              setDialog((cur) => (cur === "scan" ? null : cur));
              setScanInsert((cur) => {
                cur?.resolve(null);
                return null;
              });
            }
          }}
          api={scanApi}
          onFinished={showHint}
        />
      )}
      {mergeApi && (
        <MergePdfsDialog
          open={dialog === "merge"}
          onOpenChange={(open) => setDialog(open ? "merge" : null)}
          api={mergeApi}
          onFinished={(message, sensitiveMarkFailed) => {
            if (sensitiveMarkFailed) {
              if (onMergeSensitiveFailed) onMergeSensitiveFailed(message);
              else setMergeErrorNotice(message);
            } else {
              showHint(message);
            }
          }}
        />
      )}
      {mergeErrorNotice && (
        <div
          role="alert"
          className="fixed bottom-4 right-4 z-50 flex max-w-md items-start gap-3 rounded-lg border border-destructive/40 bg-background p-3 text-sm text-destructive shadow-lg"
        >
          <span className="flex-1">{mergeErrorNotice}</span>
          <button
            type="button"
            onClick={() => setMergeErrorNotice(null)}
            className="shrink-0 text-xs underline"
          >
            {strings.open.dismissNotice}
          </button>
        </div>
      )}
      {signingApi && doc !== undefined && (
        <SignDialog
          open={dialog === "sign"}
          onOpenChange={(open) => setDialog(open ? "sign" : null)}
          doc={doc}
          page={currentPage}
          api={signingApi}
          signaturesApi={signaturesApi}
        />
      )}
      {sensitiveApi && doc !== undefined && (
        <SensitiveDialog
          open={dialog === "sensitive"}
          onOpenChange={(open) => setDialog(open ? "sensitive" : null)}
          doc={doc}
          sensitive={document_?.sensitive === true}
          api={sensitiveApi}
          onFinished={showHint}
        />
      )}
      {doc !== undefined && (
        <DocumentPropertiesDialog
          open={dialog === "properties"}
          onOpenChange={(open) => setDialog(open ? "properties" : null)}
          doc={doc}
          api={propertiesApi}
          onPrivacyExport={savable && !document_?.encrypted ? () => setDialog("privacyExport") : undefined}
        />
      )}
      {doc !== undefined && (
        <AccessibilityCheckDialog
          open={dialog === "accessibilityCheck"}
          onOpenChange={(open) => setDialog(open ? "accessibilityCheck" : null)}
          doc={doc}
          api={accessibilityCheckApi}
          onJumpToPage={(page) => {
            setDialog(null);
            jumpPage(page);
          }}
        />
      )}
      {savable && (
        <PrivacyExportDialog
          open={dialog === "privacyExport"}
          onOpenChange={(open) => setDialog(open ? "privacyExport" : null)}
          onExport={() => savingApi.privacyExport(doc)}
          onFinished={showHint}
        />
      )}
      {savable && (
        <SanitizeDialog
          open={dialog === "sanitize"}
          onOpenChange={(open) => setDialog(open ? "sanitize" : null)}
          doc={doc}
          sensitive={document_?.sensitive === true}
          hiddenLayerCount={document_?.hiddenLayerCount ?? 0}
          hiddenLayersTruncated={document_?.hiddenLayersTruncated === true}
          onSanitize={(args) =>
            savingApi.sanitizeCopy ? savingApi.sanitizeCopy(args) : Promise.resolve(null)
          }
        />
      )}
      {savable && (
        <PageMarksDialog
          open={dialog === "pageMarks"}
          onOpenChange={(open) => setDialog(open ? "pageMarks" : null)}
          doc={doc}
          totalPages={document_?.pages.length ?? 0}
          onPageMarksCopy={(args) => savingApi.pageMarksCopy(args)}
          onFinished={showHint}
        />
      )}
      {editingApi !== undefined && doc !== undefined && (
        <DocumentWatermarkDialog
          open={dialog === "watermark"}
          onOpenChange={(open) => setDialog(open ? "watermark" : null)}
          doc={doc}
          pages={document_?.pages ?? []}
          sensitive={sensitive}
          renderer={renderer}
          annotationsApi={annotationsApi}
          applyEdit={(edit) => editingApi.applyEdit(latestDocument()?.doc ?? doc, edit)}
          onFinished={showHint}
        />
      )}
      {savable && (
        <EncryptDialog
          open={dialog === "encrypt"}
          onOpenChange={(open) => setDialog(open ? "encrypt" : null)}
          doc={doc}
          onEncrypt={(args) => savingApi.encryptCopy(args)}
          onFinished={showHint}
        />
      )}
      {savable && (
        <DecryptDialog
          open={dialog === "decrypt"}
          onOpenChange={(open) => setDialog(open ? "decrypt" : null)}
          doc={doc}
          onDecrypt={(args) => savingApi.decryptCopy(args)}
          onFinished={showHint}
        />
      )}
      {savable && (
        <CompressDialog
          open={dialog === "compress"}
          onOpenChange={(open) => setDialog(open ? "compress" : null)}
          doc={doc}
          onCompress={(args) => savingApi.compressImages(args)}
        />
      )}
      {savable && ocrApi && (
        <SearchableCopyDialog
          open={dialog === "searchableCopy"}
          onOpenChange={(open) => setDialog(open ? "searchableCopy" : null)}
          doc={doc}
          pageCount={pageCount}
          encrypted={document_?.encrypted === true}
          signed={isSigned}
          ocrProgress={ocrView.progress}
          ocrApi={ocrApi}
          onSaveSearchable={(args) =>
            savingApi.searchableCopy ? savingApi.searchableCopy(args) : Promise.resolve(null)
          }
        />
      )}
      {exportable && (
        <ExportDialog
          open={dialog === "export"}
          onOpenChange={(open) => setDialog(open ? "export" : null)}
          doc={document_.doc!}
          pageCount={pageCount}
          currentPage={currentPage}
          encrypted={document_.encrypted === true}
          preset={exportPreset}
          api={exportApi}
          onFinished={showHint}
          ocrProgress={ocrView.progress}
        />
      )}
      {summaryApi && document_?.doc !== undefined && (
        <AnnotationSummaryDialog
          open={dialog === "exportAnnotations"}
          onOpenChange={(open) => setDialog(open ? "exportAnnotations" : null)}
          doc={document_.doc}
          api={summaryApi}
          onClose={() => setDialog(null)}
          onFinished={showHint}
        />
      )}
      {editingApi !== undefined && doc !== undefined && (
        <ImportXfdfDialog
          outcome={importXfdfOutcome}
          onClose={() => setImportXfdfOutcome(null)}
          onConfirm={(importId) =>
            editingApi.applyEdit(latestDocument()?.doc ?? doc, {
              kind: "importAnnotations",
              import: importId,
            })
          }
          onFinished={showDoneHint}
        />
      )}
      {editingApi !== undefined && doc !== undefined && (
        <ImportFormDataDialog
          outcome={importFormDataOutcome}
          onClose={() => setImportFormDataOutcome(null)}
          onConfirm={(importId) =>
            editingApi.applyEdit(latestDocument()?.doc ?? doc, {
              kind: "importFormData",
              import: importId,
            })
          }
          onFinished={showDoneHint}
        />
      )}
      {compareApi && doc !== undefined && otherTabs && otherTabs.length > 0 && (
        <CompareDialog
          open={dialog === "compare"}
          onOpenChange={(open) => setDialog(open ? "compare" : null)}
          currentDoc={doc}
          currentDisplayName={document_?.displayName}
          otherTabs={otherTabs}
          api={compareApi}
          onJumpToPage={goToPage}
        />
      )}
      {doc !== undefined && otherTabs && otherTabs.length > 0 && (
        <VisualCompareDialog
          open={dialog === "compareVisual"}
          onOpenChange={(open) => setDialog(open ? "compareVisual" : null)}
          currentDoc={doc}
          currentDisplayName={document_?.displayName}
          currentPages={document_?.pages}
          otherTabs={otherTabs}
          renderApi={renderApi}
          onJumpToPage={goToPage}
        />
      )}
      {printJob && (
        <PrintPages
          pages={printJob.pages}
          layout={printJob.layout}
          order={printJob.order}
          border={printJob.border}
          onDone={() => {
            freePrintPages(printJob.pages);
            setPrintJob(null);
          }}
        />
      )}
      <SettingsDialog
        open={dialog === "settings"}
        onOpenChange={(open) => setDialog(open ? "settings" : null)}
        recentApi={recentApi}
        updatesApi={updatesApi}
        ocrApi={ocrApi}
        fontsApi={fontsApi}
        passwordsApi={passwordsApi}
        sensitiveApi={sensitiveApi}
        signaturesApi={signaturesApi}
        signingApi={signingApi}
      />
      {signaturesApi && (
        <SignaturesDialog
          open={dialog === "signatures"}
          onOpenChange={(open) => setDialog(open ? "signatures" : null)}
          api={signaturesApi}
          doc={doc}
          onSelect={(picture) => {
            setTool({ kind: "picture", picture });
            showHint(strings.annotations.placeSignature);
            setDialog(null);
          }}
          onError={(error) => {
            const code = errorCodeOf(error);
            showHint(
              code === "limitExceeded"
                ? strings.annotations.tooManyPictures
                : code === "tooLarge"
                  ? strings.annotations.pictureTooLarge
                  : strings.annotations.pictureFailed,
            );
          }}
        />
      )}
      <AboutDialog
        open={dialog === "about"}
        onOpenChange={(open) => setDialog(open ? "about" : null)}
        version={APP_VERSION}
      />
      {linkEditDialogState && (
        <LinkEditDialog
          key={linkEditDialogSession.id}
          mode={linkEditDialogState.mode}
          pageCount={pageCount}
          initialTarget={
            linkEditDialogState.mode === "edit"
              ? linkEditDialogState.link.target.kind === "uri"
                ? { kind: "uri", uri: linkEditDialogState.link.target.uri }
                : linkEditDialogState.link.target.kind === "page"
                  ? { kind: "page", page: linkEditDialogState.link.target.pageIndex }
                  : undefined
              : undefined
          }
          onConfirm={confirmLinkEdit}
          onDelete={linkEditDialogState.mode === "edit" ? deleteLinkFromDialog : undefined}
          onCancel={() => {
            linkEditCancelledRef.current = linkEditDialogState;
            setLinkEditDialogState(null);
          }}
        />
      )}
    </TooltipProvider>
  );
}
