// The window's tabs (MVP-14, ADR 0012), derived from open events and the user's tab actions.
// Pure, so it is tested without IPC.

import type { ShellDocument, ShellState } from "@/features/shell/model";
import type {
  CaptureProtection,
  DocumentId,
  DocumentInfo,
  ErrorCode,
  ExplorerCreateStatus,
  NotRemembered,
  OpenEvent,
  TabId,
} from "@/ipc/generated/contract";

export type TabContent =
  | { kind: "loading" }
  | { kind: "open"; document: ShellDocument; hasOutline: boolean }
  /**
   * An encrypted file waits for its password (MVP-16); `wrong` after one that did not open it.
   * `canRemember`: the user may ask for the password to be remembered (B2-26, ADR 0017);
   * `rememberedFailed`: the one the app remembered did not open the file.
   */
  | { kind: "password"; wrong: boolean; canRemember: boolean; rememberedFailed: boolean }
  | { kind: "error"; code: ErrorCode };

export type Tab = { tab: TabId; displayName: string; content: TabContent };

export type TabsNotice =
  /** Files dropped or picked beyond the tab limit were not opened. */
  | { kind: "tabLimit"; ignoredFiles: number }
  /** A command to the main process failed outright (e.g. the open dialog could not be shown). */
  | { kind: "failed"; code: ErrorCode }
  /** The password opened the file, but was not remembered as the user asked (B2-26). */
  | { kind: "notRemembered"; reason: NotRemembered };

export type TabsState = {
  /** In the order the tabs were added. */
  tabs: Tab[];
  /** The window is to close, but these tabs have unsaved changes (B2-02): ask the user first. */
  closeRequest: TabId[] | null;
  active: TabId | null;
  /** Tabs the user closed. Tab ids are never reused, so events still on their way for these are ignored. */
  closed: TabId[];
  /** Files are being dragged over the window. */
  dragActive: boolean;
  notice: TabsNotice | null;
  /** Progress of creating a PDF from Explorer's context menu (`--create-pdf-from`, B5-13). */
  explorerCreate: ExplorerCreateStatus | null;
  /** Whether the window is kept out of screen captures, while a sensitive document is open (B3-13). */
  captureProtection: CaptureProtection;
};

export type TabsAction =
  | { type: "event"; event: OpenEvent }
  | { type: "activate"; tab: TabId }
  | { type: "step"; by: 1 | -1 }
  | { type: "closed"; tab: TabId }
  | { type: "failed"; code: ErrorCode }
  | { type: "notRemembered"; reason: NotRemembered }
  | { type: "dismissNotice" }
  | { type: "dismissExplorerCreate" }
  | { type: "dismissCloseRequest" };

export const initialTabs: TabsState = {
  tabs: [],
  closeRequest: null,
  active: null,
  closed: [],
  dragActive: false,
  notice: null,
  explorerCreate: null,
  captureProtection: "off",
};

export function toShellDocument(info: DocumentInfo): ShellDocument {
  return {
    doc: info.doc,
    displayName: info.displayName,
    pages: info.pages,
    findings: info.security.findings,
    scanComplete: info.security.scanComplete,
    remoteAddresses: info.security.remoteAddresses,
    permissions: info.permissions,
    unsaved: info.unsaved,
    encrypted: info.encrypted,
    canUndo: info.canUndo,
    canRedo: info.canRedo,
    recovery: info.recovery,
    hasForm: info.hasForm,
    passwordRemembered: info.passwordRemembered,
    passwordRecalled: info.passwordRecalled,
    sensitive: info.sensitive,
    pageLabels: info.pageLabels ?? undefined,
    hiddenLayerCount: info.hiddenLayerCount,
    hiddenLayersTruncated: info.hiddenLayersTruncated,
  };
}

/** Whether the tab's document has unsaved changes (B2-02). */
export function isUnsaved(tab: Tab): boolean {
  return tab.content.kind === "open" && tab.content.document.unsaved === true;
}

/** Element ids that tie a tab to its panel (aria-controls, aria-labelledby). */
export const tabElementId = (tab: TabId) => `tab-${tab}`;
export const tabPanelId = (tab: TabId) => `tabpanel-${tab}`;

/** What a tab's pane shows. */
export function shellState(tab: Tab): ShellState {
  switch (tab.content.kind) {
    case "loading":
      return { kind: "loading", displayName: tab.displayName };
    case "open":
      return { kind: "open", document: tab.content.document };
    case "password":
      return {
        kind: "password",
        displayName: tab.displayName,
        wrong: tab.content.wrong,
        canRemember: tab.content.canRemember,
        rememberedFailed: tab.content.rememberedFailed,
      };
    case "error":
      return { kind: "error", code: tab.content.code, displayName: tab.displayName };
  }
}

/** The document a tab shows, once it has opened. */
export function docOf(tab: Tab): DocumentId | null {
  return tab.content.kind === "open" ? (tab.content.document.doc ?? null) : null;
}

/**
 * Adds `tab` or replaces the tab with its id. A new tab is shown at once when `show` is set;
 * a page that was reloaded hears about the existing tabs again and shows the first one.
 */
function upsert(state: TabsState, tab: Tab, show: boolean): TabsState {
  if (state.closed.includes(tab.tab)) return state;
  const index = state.tabs.findIndex((existing) => existing.tab === tab.tab);
  const tabs = index === -1 ? [...state.tabs, tab] : state.tabs.map((existing, i) => (i === index ? tab : existing));
  const active = (index === -1 && show) || state.active === null ? tab.tab : state.active;
  return { ...state, tabs, active };
}

export function reduceTabs(state: TabsState, action: TabsAction): TabsState {
  switch (action.type) {
    case "activate":
      return state.tabs.some((tab) => tab.tab === action.tab) ? { ...state, active: action.tab } : state;
    case "step": {
      if (state.tabs.length === 0) return state;
      const index = state.tabs.findIndex((tab) => tab.tab === state.active);
      const next = (index + action.by + state.tabs.length) % state.tabs.length;
      return { ...state, active: state.tabs[next]?.tab ?? state.active };
    }
    case "closed": {
      const index = state.tabs.findIndex((tab) => tab.tab === action.tab);
      if (index === -1) return state;
      const tabs = state.tabs.filter((tab) => tab.tab !== action.tab);
      // Like a browser: the tab on the right takes the closed one's place, else the one on the left.
      const active = state.active === action.tab ? (tabs[index] ?? tabs[index - 1] ?? null)?.tab ?? null : state.active;
      return { ...state, tabs, active, closed: [...state.closed, action.tab] };
    }
    case "failed":
      return { ...state, notice: { kind: "failed", code: action.code } };
    case "notRemembered":
      return { ...state, notice: { kind: "notRemembered", reason: action.reason } };
    case "dismissNotice":
      return { ...state, notice: null };
    case "dismissExplorerCreate":
      return { ...state, explorerCreate: null };
    case "dismissCloseRequest":
      return { ...state, closeRequest: null };
    case "event":
      break;
  }
  const event = action.event;
  switch (event.kind) {
    case "dragHover":
      return { ...state, dragActive: event.active };
    case "opening":
      return {
        ...upsert(state, { tab: event.tab, displayName: event.displayName, content: { kind: "loading" } }, true),
        dragActive: false,
      };
    case "opened": {
      // An open tab hearing about its document again: it was edited or saved (B2-02).
      const shown = state.tabs.find((tab) => tab.tab === event.tab)?.content;
      const session = shown?.kind === "open" ? shown.document.session : event.info.doc;
      return upsert(
        state,
        {
          tab: event.tab,
          displayName: event.info.displayName,
          content: {
            kind: "open",
            document: { ...toShellDocument(event.info), session },
            hasOutline: event.info.hasOutline,
          },
        },
        false,
      );
    }
    case "passwordNeeded":
      return upsert(
        state,
        {
          tab: event.tab,
          displayName: event.displayName,
          content: {
            kind: "password",
            wrong: event.wrong,
            canRemember: event.canRemember,
            rememberedFailed: event.rememberedFailed,
          },
        },
        false,
      );
    case "failed":
      return upsert(
        state,
        { tab: event.tab, displayName: event.displayName, content: { kind: "error", code: event.error.code } },
        false,
      );
    case "tabLimit":
      return { ...state, notice: { kind: "tabLimit", ignoredFiles: event.ignoredFiles } };
    case "closeRequested":
      return { ...state, closeRequest: event.tabs };
    case "captureProtection":
      return { ...state, captureProtection: event.state };
    case "explorerCreate":
      return { ...state, explorerCreate: event.status.phase === "idle" ? null : event.status };
    // How recognising the text of scanned pages goes (B2-10) is told apart before the tabs
    // hear of it (useTabs): it is not about the tabs themselves.
    case "ocr":
    case "ocrPage":
      return state;
  }
}
