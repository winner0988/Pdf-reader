import { describe, expect, it } from "vitest";

import { LONGER_SLACK_PT, lineLength, lineProblem, lineText, notesOn, validateLineText } from "@/features/editText/model";
import { strings } from "@/i18n";
import { LIMITS, type EditableLine, type PreparedTextLine } from "@/ipc/generated/contract";

const t = strings.editText;

/** A line 100 pt long from (72, 100), turned `degrees` about its start. */
function line(degrees = 0, room = 300): EditableLine {
  const turn = (degrees * Math.PI) / 180;
  const end = { x: 72 + 100 * Math.cos(turn), y: 100 + 100 * Math.sin(turn) };
  return {
    id: 0,
    text: "Hello World",
    rect: { x0: 72, y0: 100, x1: 172, y1: 114 },
    quad: { ul: { x: 72, y: 100 }, ur: end, ll: { x: 72, y: 114 }, lr: { x: end.x, y: end.y + 14 } },
    size: 12,
    color: { r: 0, g: 0, b: 0 },
    font: { name: "Helvetica", bold: false, italic: false, serif: false, monospaced: false },
    room,
    scanned: false,
    refusal: null,
  };
}

const prepared = (more: Partial<PreparedTextLine> = {}): PreparedTextLine => ({
  model: null,
  fontName: "Helvetica",
  substituted: false,
  viewOnly: false,
  width: 90,
  ...more,
});

describe("the new words of a line (B7-13, #750)", () => {
  it("go on the page as one line with single spaces, keeping other spaces such as the ideographic one", () => {
    expect(lineText("  Hello \t  World\r\n ")).toBe("Hello World");
    expect(lineText("你好　世界")).toBe("你好　世界");
    expect(lineText("a b")).toBe("a b");
  });

  it("are checked as the main process checks them", () => {
    expect(validateLineText("   ")).toBe(t.emptyError);
    expect(validateLineText("Bad\u0007")).toBe(t.controlCharError);
    expect(validateLineText("Bad‮")).toBe(t.controlCharError);
    // Counted in UTF-8 bytes, after the spaces are made single: three bytes a character here.
    const most = "字".repeat(Math.floor(LIMITS.maxEditableLineBytes / 3));
    expect(validateLineText(most)).toBeNull();
    expect(validateLineText(`${most}字`)).toBe(t.tooLongError);
    expect(validateLineText(`  ${most}  `)).toBeNull();
    expect(validateLineText("Hello Earth")).toBeNull();
  });

  it("are measured along the line, whichever way it runs", () => {
    expect(lineLength(line())).toBeCloseTo(100);
    expect(lineLength(line(30))).toBeCloseTo(100);
    expect(lineLength(line(90))).toBeCloseTo(100);
  });

  it("go in at once when there is nothing to say about them", () => {
    expect(notesOn(line(), prepared())).toEqual([]);
    expect(notesOn(line(), prepared({ width: 100 + LONGER_SLACK_PT }))).toEqual([]);
    expect(notesOn(line(30), prepared({ width: 99 }))).toEqual([]);
  });

  it("say which font stands in, that it may only be viewed and printed, and how much longer they are", () => {
    expect(notesOn(line(), prepared({ substituted: true, fontName: "Arial" }))).toEqual([t.substituted("Arial")]);
    expect(notesOn(line(), prepared({ viewOnly: true, fontName: "Font" }))).toEqual([t.viewOnly("Font")]);
    expect(notesOn(line(), prepared({ width: 120.2 }))).toEqual([t.longer(21)]);
    // Past the room the line has: the words reach the text beyond it, or the edge of the page.
    expect(notesOn(line(0, 110), prepared({ width: 120 }))).toEqual([t.overlaps(20)]);
    // A line that already reached past its room: words no longer than it reach no further.
    expect(notesOn(line(0, 50), prepared({ width: 90 }))).toEqual([]);
    expect(notesOn(line(0, 50), prepared({ width: 101 }))).toEqual([t.overlaps(1)]);
    expect(
      notesOn(line(0, 110), prepared({ substituted: true, viewOnly: true, fontName: "Arial", width: 150 })),
    ).toEqual([t.substituted("Arial"), t.viewOnly("Arial"), t.overlaps(50)]);
    // A scanned line always marks the font as substituted (#751).
    expect(
      notesOn({ ...line(), scanned: true }, prepared({ substituted: false, fontName: "Arial" })),
    ).toEqual([t.substituted("Arial")]);
  });

  it("say why they could not be got ready or put in", () => {
    expect(lineProblem({ code: "invalidArgument", message: "" })).toBe(t.changed);
    expect(lineProblem({ code: "fontUnavailable", message: "" })).toBe(t.noFont);
    expect(lineProblem({ code: "fontMissingGlyphs", message: "" })).toBe(t.noFont);
    expect(lineProblem({ code: "signed", message: "" })).toBe(t.unusable.signed);
    expect(lineProblem({ code: "notAllowed", message: "" })).toBe(t.unusable.notAllowed);
    expect(lineProblem({ code: "limitExceeded", message: "" })).toBe(strings.pages.saveFirst);
    expect(lineProblem({ code: "workerCrashed", message: "" })).toBe(strings.error.messages.workerCrashed);
    expect(lineProblem(new Error("no code"))).toBe(t.failed);
    expect(lineProblem({ code: "internal", message: "" })).toBe(t.failed);
  });
});
