// Practice paper template: one file makes every document.
//
//   --input mode=dpp      the question paper for students (one set)
//   --input mode=answers  the answer key for the teacher (all sets)
//
// Everything printed comes from data.json, which our code writes. Model text
// is shown as plain text (`#q.question`), never run as Typst code.
//
// data.json:
//   paper      the paper; in dpp mode its questions are this set's
//   date       "25-11-2026"
//   set_label  dpp mode: "A", "B"... or null for a single set
//   sets       answers mode: [{label, questions}], one per set

#let data = json("data.json")
#let paper = data.paper
#let mode = sys.inputs.at("mode", default: "dpp")
#let hindi = paper.language == "hi"
#let label(hi, en) = if hindi { hi } else { en }
#let letters = ("a", "b", "c", "d")
#let set-label = data.at("set_label", default: none)
#let sets = data.at("sets", default: ((label: none, questions: paper.questions),))
#let set-name(name) = label("सेट ", "Set ") + name

#set document(title: paper.title)
#set page(
  paper: "a4",
  margin: (x: 1.6cm, top: 1.4cm, bottom: 1.6cm),
  footer: context [
    #set text(8pt, fill: luma(110))
    #paper.subject · #paper.topic
    #h(1fr)
    #counter(page).display("1 / 1", both: true)
  ],
)
// Nirmala UI ships with Windows; the Noto fonts are for Linux servers later.
#set text(
  font: ("Nirmala UI", "Noto Sans Devanagari", "Noto Sans"),
  size: 11pt,
  lang: if hindi { "hi" } else { "en" },
)
#set par(leading: 0.75em)

// ---- Heading ---------------------------------------------------------------
// With several sets, a big boxed "Set B" in the corner lets the teacher hand
// out alternate sets at a glance.
#if mode == "dpp" and set-label != none {
  place(top + right, box(
    stroke: 1.2pt,
    inset: (x: 10pt, y: 6pt),
    radius: 3pt,
    text(14pt, weight: "bold", set-name(set-label)),
  ))
}
#align(center)[
  #text(16pt, weight: "bold", paper.title)
  #v(1pt)
  #text(10pt)[#paper.class_or_exam · #paper.subject · #paper.topic]
  #if mode == "answers" [
    #v(2pt)
    #text(13pt, weight: "bold", label("उत्तर कुंजी", "Answer Key"))
  ]
]

#if mode == "dpp" [
  #v(4pt)
  #grid(
    columns: (3fr, 2fr, 2fr),
    column-gutter: 10pt,
    [#label("नाम", "Name"): #box(width: 1fr, line(length: 100%, stroke: 0.4pt))],
    [#label("रोल नं.", "Roll No."): #box(width: 1fr, line(length: 100%, stroke: 0.4pt))],
    [#label("दिनांक", "Date"): #data.date],
  )
  #if paper.instructions.len() > 0 [
    #v(4pt)
    #text(weight: "bold", label("निर्देश:", "Instructions:"))
    #list(..paper.instructions)
  ]
]

#line(length: 100%, stroke: 0.6pt)
#v(4pt)

// ---- Questions (student paper) ---------------------------------------------
#if mode == "dpp" {
  for (i, q) in paper.questions.enumerate() {
    // Keep each question and its options together on one page.
    block(breakable: false, below: 1.1em)[
      #text(weight: "bold")[#(i + 1).] #q.question
      #v(1pt)
      #pad(left: 1.2em, grid(
        columns: (1fr, 1fr),
        column-gutter: 14pt,
        row-gutter: 7pt,
        ..q.options.enumerate().map(((j, option)) => [(#letters.at(j)) #option]),
      ))
    ]
  }
}

// ---- Answer key (teacher copy) ---------------------------------------------
#let bold(body) = text(weight: "bold", body)

// The full key for one set: answer text and explanation per question.
#let key-table(questions) = table(
  columns: (auto, auto, 1fr),
  inset: 6pt,
  stroke: 0.5pt + luma(160),
  table.header(
    bold(label("प्रश्न", "Q.")),
    bold(label("उत्तर", "Answer")),
    bold(label("व्याख्या", "Explanation")),
  ),
  ..questions.enumerate().map(((i, q)) => (
    [#(i + 1)],
    [(#letters.at(q.answer_index)) #q.options.at(q.answer_index)],
    [#q.explanation],
  )).flatten(),
)

#if mode == "answers" {
  if sets.len() == 1 {
    key-table(sets.at(0).questions)
  } else {
    // Quick grid first: row = question number on the sheet, column = set.
    // This is what a teacher needs to mark a pile of mixed sets quickly.
    bold(label("त्वरित उत्तर तालिका", "Quick answer grid"))
    v(2pt)
    table(
      columns: (auto,) + sets.map(_ => 1fr),
      align: center,
      inset: 5pt,
      stroke: 0.5pt + luma(160),
      table.header(
        bold(label("प्रश्न", "Q.")),
        ..sets.map(s => bold(set-name(s.label))),
      ),
      ..range(sets.at(0).questions.len()).map(i => (
        [#(i + 1)],
        ..sets.map(s => [(#letters.at(s.questions.at(i).answer_index))]),
      )).flatten(),
    )
    // Then each set's full key, each starting on a new page.
    for s in sets {
      pagebreak()
      text(13pt, weight: "bold", set-name(s.label))
      v(4pt)
      key-table(s.questions)
    }
  }
}
