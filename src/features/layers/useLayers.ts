// Loads the layer list of an open document and reloads it whenever `doc` changes (e.g. after undo
// or reload, when MuPDF resets layer states to the file's defaults) (B5-05, Issue #442).

import { useCallback, useEffect, useRef, useState } from "react";

import type { LayersApi } from "@/features/layers/api";
import type { DocumentId, LayersResult } from "@/ipc/generated/contract";

export type LayersView =
  | { status: "none" }
  | { status: "loading" }
  | { status: "failed" }
  | { status: "ready"; result: LayersResult };

export type LayersState = {
  view: LayersView;
  toggling: boolean;
  toggleFailed: boolean;
  toggle: (index: number) => void;
};

type Loaded = {
  doc: DocumentId;
  session?: number;
  view: LayersView;
};

export function useLayers(
  api: LayersApi | undefined,
  doc: DocumentId | null,
  session?: number,
  onToggled?: () => void,
): LayersState {
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [toggling, setToggling] = useState(false);
  const [toggleFailed, setToggleFailed] = useState(false);

  const onToggledRef = useRef(onToggled);
  useEffect(() => {
    onToggledRef.current = onToggled;
  });

  const activeDocRef = useRef(doc);
  useEffect(() => {
    activeDocRef.current = doc;
  });

  useEffect(() => {
    if (!api || doc === null) return;
    let current = true;
    api.getLayers(doc).then(
      (result) => {
        if (!current) return;
        setToggleFailed(false);
        setLoaded({ doc, session, view: { status: "ready", result } });
      },
      () => {
        if (!current) return;
        setLoaded({ doc, session, view: { status: "failed" } });
      },
    );
    return () => {
      current = false;
    };
  }, [api, doc, session]);

  const toggle = useCallback(
    (index: number) => {
      if (!api || doc === null || toggling) return;
      setToggling(true);
      setToggleFailed(false);
      api.toggleLayer(doc, index).then(
        (result) => {
          if (activeDocRef.current !== doc) return;
          setToggling(false);
          setLoaded({ doc, session, view: { status: "ready", result } });
          onToggledRef.current?.();
        },
        () => {
          if (activeDocRef.current !== doc) return;
          setToggling(false);
          setToggleFailed(true);
        },
      );
    },
    [api, doc, session, toggling],
  );

  let view: LayersView;
  if (!api || doc === null) {
    view = { status: "none" };
  } else if (loaded?.doc === doc) {
    view = loaded.view;
  } else if (session !== undefined && loaded?.session === session && loaded.view.status === "ready") {
    view = loaded.view;
  } else {
    view = { status: "loading" };
  }

  return { view, toggling, toggleFailed, toggle };
}
