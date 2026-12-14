//! A practice paper: what we ask the model for, and the checks we run on
//! what comes back.
//!
//! The model only writes *content*. Layout, numbering, option letters and
//! the answer key all come from code and the Typst template, so they are
//! always consistent and cost no output tokens.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Most questions we'll put on one paper.
pub const MAX_QUESTIONS: usize = 30;

/// Instructions for the model. The teacher's own request is sent separately
/// as the user message, so it is treated as a request, not as rules.
pub const SYSTEM_PROMPT: &str = "\
You create DPPs (daily practice papers) for Indian teachers: school classes, board exams, \
and teaching exams such as TET and CTET.

The teacher's request may be in Hindi, English or Hinglish and may be very short. From it, \
work out the class or exam, the subject, the topic, how many questions (default 10, at most 30) \
and the difficulty (default medium).

Rules:
- Stay on the topic the teacher named. If they ask for one chapter or concept (for example \
संधि, Ohm's law, Piaget), every question must test that topic and nothing else from the \
subject. Only cover the whole subject when no topic is given.
- Use the language the teacher asks for. If they don't say, write Hindi-medium subjects \
(Hindi grammar and literature, and anything requested in Hindi or Hinglish) in Hindi using \
Devanagari, and everything else in English. Set `language` to \"hi\" or \"en\" to match.
- Every question is multiple choice with exactly 4 options and exactly one correct answer. \
`answer_index` is the position of the correct option: 0, 1, 2 or 3.
- Before writing each explanation, make sure the answer is really correct. The explanation \
must agree with the option at `answer_index`.
- Don't put letters like (a) or A. in front of options; the paper adds them. The options \
may be reordered, so explanations must not mention option letters or positions either.
- No two questions may test the same fact.
- `title` is a short heading for the paper. `instructions` are 1 to 3 short lines for students.

Reply only with JSON.";

/// The whole paper, as the model writes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Paper {
    pub title: String,
    /// e.g. "कक्षा 10", "Class 12", "CTET Paper 1".
    pub class_or_exam: String,
    pub subject: String,
    pub topic: String,
    /// "hi" or "en": picks the headings and hyphenation in the PDF.
    pub language: String,
    pub instructions: Vec<String>,
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Question {
    pub question: String,
    pub options: Vec<String>,
    /// Position of the correct option (0 = first).
    pub answer_index: usize,
    pub explanation: String,
}

/// The JSON Schema sent with the request. It mirrors the structs above;
/// serde then checks the reply against the structs themselves.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": {"type": "string"},
            "class_or_exam": {"type": "string"},
            "subject": {"type": "string"},
            "topic": {"type": "string"},
            "language": {"type": "string", "enum": ["hi", "en"]},
            "instructions": {"type": "array", "items": {"type": "string"}},
            "questions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": {"type": "string"},
                        "options": {"type": "array", "items": {"type": "string"}},
                        "answer_index": {"type": "integer"},
                        "explanation": {"type": "string"}
                    },
                    "required": ["question", "options", "answer_index", "explanation"]
                }
            }
        },
        "required": ["title", "class_or_exam", "subject", "topic", "language",
                     "instructions", "questions"]
    })
}

/// Fix what can be fixed and drop what can't. Returns a note for every
/// change, so the teacher (and we) can see what the model got wrong.
///
/// These checks are about *shape*: 4 options, a valid answer, no repeats.
/// Whether an answer is actually *right* needs a second model pass (the
/// "check" step planned for E5).
pub fn tidy(paper: &mut Paper) -> Vec<String> {
    let mut notes = Vec::new();
    // Accept "hindi", "Hindi (Devanagari)" and the like; anything else is English.
    let language = paper.language.trim().to_lowercase();
    paper.language = if language.starts_with("hi") {
        "hi"
    } else {
        "en"
    }
    .to_string();
    paper.instructions.retain(|line| !line.trim().is_empty());

    let mut kept: Vec<Question> = Vec::new();
    for (index, mut question) in std::mem::take(&mut paper.questions).into_iter().enumerate() {
        let number = index + 1;
        question.question = question.question.trim().to_string();
        for option in &mut question.options {
            *option = strip_option_label(option).to_string();
        }
        let problem = if question.question.is_empty() {
            Some("it has no text".to_string())
        } else if question.options.len() != 4 {
            Some(format!(
                "it has {} options instead of 4",
                question.options.len()
            ))
        } else if question.options.iter().any(|option| option.is_empty()) {
            Some("an option is empty".to_string())
        } else if has_repeated_option(&question.options) {
            Some("two of its options are the same".to_string())
        } else if question.answer_index >= question.options.len() {
            Some(format!(
                "its answer number {} doesn't exist",
                question.answer_index
            ))
        } else if kept
            .iter()
            .any(|earlier| same_text(&earlier.question, &question.question))
        {
            Some("it repeats an earlier question".to_string())
        } else {
            None
        };
        match problem {
            Some(problem) => notes.push(format!("dropped question {number}: {problem}")),
            None => kept.push(question),
        }
    }
    if kept.len() > MAX_QUESTIONS {
        notes.push(format!(
            "kept the first {MAX_QUESTIONS} of {} questions",
            kept.len()
        ));
        kept.truncate(MAX_QUESTIONS);
    }
    paper.questions = kept;
    notes
}

/// "(a) Paris" / "a) Paris" / "A. Paris" -> "Paris". Small models often add
/// letters even when told not to, and the template adds its own.
fn strip_option_label(option: &str) -> &str {
    let text = option.trim();
    let mut chars = text.char_indices();
    let rest = match chars.next() {
        Some((_, '(')) => match (chars.next(), chars.next()) {
            (Some((_, letter)), Some((at, ')'))) if letter.is_ascii_alphabetic() => &text[at + 1..],
            _ => return text,
        },
        Some((_, letter)) if letter.is_ascii_alphabetic() => match chars.next() {
            Some((at, ')' | '.')) => &text[at + 1..],
            _ => return text,
        },
        _ => return text,
    };
    // Only strip if real text follows, so "A." on its own isn't emptied.
    let rest = rest.trim_start();
    if rest.is_empty() { text } else { rest }
}

/// Two options with the same text make a question unfair (and often mean
/// the model lost track), so such questions are dropped.
fn has_repeated_option(options: &[String]) -> bool {
    options
        .iter()
        .enumerate()
        .any(|(i, a)| options[i + 1..].iter().any(|b| same_text(a, b)))
}

/// Same text apart from spacing and case.
fn same_text(a: &str, b: &str) -> bool {
    let normal = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    normal(a) == normal(b)
}

// ---------------------------------------------------------------------------
// Spreading the correct answers over (a)-(d)
// ---------------------------------------------------------------------------

/// Move each correct answer to a fair, unpredictable position.
///
/// Models tend to put the right answer in the first two slots, and students
/// pick up on patterns like "it's never (d)". So we spread the answers
/// evenly over (a)-(d) (10 questions -> 3, 3, 2, 2), in a random order, and
/// shuffle the wrong options around them. The same `seed` always gives the
/// same paper, which keeps tests repeatable.
///
/// Questions that depend on their order, such as "all of the above", stay
/// exactly as written (see [`must_keep_order`]).
pub fn balance_answers(paper: &mut Paper, seed: u64) {
    let mut rng = Rng(seed);
    let movable: Vec<usize> = (0..paper.questions.len())
        .filter(|&index| !must_keep_order(&paper.questions[index]))
        .collect();

    // Positions 0,1,2,3,0,1,2,3,... (as even as the count allows), shuffled.
    let mut targets: Vec<usize> = (0..movable.len()).map(|i| i % 4).collect();
    rng.shuffle(&mut targets);

    for (index, target) in movable.into_iter().zip(targets) {
        let question = &mut paper.questions[index];
        let correct = question.options.remove(question.answer_index);
        let mut options = std::mem::take(&mut question.options);
        rng.shuffle(&mut options); // the three wrong ones
        options.insert(target, correct);
        question.options = options;
        question.answer_index = target;
    }
}

// ---------------------------------------------------------------------------
// Several sets (A, B, C, D) of the same paper
// ---------------------------------------------------------------------------

/// Most versions one paper can be printed in (sets A to D).
pub const MAX_SETS: usize = 4;

/// One printable version of a paper: the same questions in its own order,
/// with its own answer positions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PaperSet {
    /// "A", "B"...; `None` when there's only one set (nothing to label).
    pub label: Option<String>,
    pub questions: Vec<Question>,
}

/// Make `count` versions of `paper` so students sitting side by side can't
/// copy: set A keeps the model's question order, the others shuffle it, and
/// every set spreads its answers evenly over (a)-(d) with its own seed.
///
/// `count` is kept within 1..=[`MAX_SETS`].
pub fn make_sets(paper: &Paper, count: usize, seed: u64) -> Vec<PaperSet> {
    let count = count.clamp(1, MAX_SETS);
    let original_order: Vec<&str> = paper
        .questions
        .iter()
        .map(|q| q.question.as_str())
        .collect();

    (0..count)
        .map(|index| {
            // A different, repeatable seed per set.
            let mut rng = Rng(seed ^ (index as u64 + 1).wrapping_mul(0xA24B_AED4_963E_E407));
            let mut version = paper.clone();
            if index > 0 && version.questions.len() > 1 {
                // Reshuffle if we happen to land on set A's order again.
                for _ in 0..10 {
                    rng.shuffle(&mut version.questions);
                    let order: Vec<&str> = version
                        .questions
                        .iter()
                        .map(|q| q.question.as_str())
                        .collect();
                    if order != original_order {
                        break;
                    }
                }
            }
            balance_answers(&mut version, rng.next());
            PaperSet {
                label: (count > 1).then(|| char::from(b'A' + index as u8).to_string()),
                questions: version.questions,
            }
        })
        .collect()
}

/// Should this question keep its options in the order the model wrote?
///
/// Yes if an option refers to the others ("all of the above", "both (a)
/// and (b)") or if the explanation names a position: moving options would
/// make those wrong. Also yes for anything other than exactly 4 options.
fn must_keep_order(question: &Question) -> bool {
    const REFERS_TO_OTHERS: &[&str] = &[
        "above",
        "none of these",
        "all of these",
        "both",
        "उपर्युक्त",
        "उपरोक्त",
        "इनमें से",
        "दोनों",
        "सभी विकल्प",
    ];
    const LETTER_MARKS: &[&str] = &[
        "(a)",
        "(b)",
        "(c)",
        "(d)",
        "(क)",
        "(ख)",
        "(ग)",
        "(घ)",
        "option a",
        "option b",
        "option c",
        "option d",
        "विकल्प क",
        "विकल्प ख",
        "विकल्प ग",
        "विकल्प घ",
    ];
    let mentions = |text: &str, marks: &[&str]| {
        let text = text.to_lowercase();
        marks.iter().any(|mark| text.contains(mark))
    };
    question.options.len() != 4
        || question.answer_index >= question.options.len()
        || question
            .options
            .iter()
            .any(|option| mentions(option, REFERS_TO_OTHERS) || mentions(option, LETTER_MARKS))
        || mentions(&question.explanation, LETTER_MARKS)
}

/// A tiny random number generator (SplitMix64). Plenty for shuffling four
/// options, and it saves a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Fisher-Yates: every order is equally likely.
    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = (self.next() % (i as u64 + 1)) as usize;
            items.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(text: &str, options: &[&str], answer_index: usize) -> Question {
        Question {
            question: text.into(),
            options: options.iter().map(|option| option.to_string()).collect(),
            answer_index,
            explanation: "because".into(),
        }
    }

    fn paper(questions: Vec<Question>) -> Paper {
        Paper {
            title: "संधि".into(),
            class_or_exam: "कक्षा 10".into(),
            subject: "हिंदी".into(),
            topic: "संधि".into(),
            language: "hi".into(),
            instructions: vec!["सभी प्रश्न हल करें।".into(), "  ".into()],
            questions,
        }
    }

    #[test]
    fn schema_parses_a_model_reply() {
        let reply = json!({
            "title": "t", "class_or_exam": "c", "subject": "s", "topic": "t",
            "language": "hi", "instructions": [],
            "questions": [{"question": "q", "options": ["1","2","3","4"],
                           "answer_index": 2, "explanation": "e"}]
        });
        let parsed: Paper = serde_json::from_value(reply).unwrap();
        assert_eq!(parsed.questions[0].answer_index, 2);
        assert_eq!(
            schema()["properties"]["language"]["enum"],
            json!(["hi", "en"])
        );
    }

    #[test]
    fn keeps_good_questions_and_explains_dropped_ones() {
        let mut p = paper(vec![
            question("अच्छा प्रश्न?", &["क", "ख", "ग", "घ"], 1),
            question("तीन विकल्प?", &["क", "ख", "ग"], 0),
            question("गलत उत्तर संख्या?", &["क", "ख", "ग", "घ"], 4),
            question("  अच्छा   प्रश्न? ", &["क", "ख", "ग", "घ"], 0),
            question("", &["क", "ख", "ग", "घ"], 0),
        ]);
        let notes = tidy(&mut p);
        assert_eq!(p.questions.len(), 1);
        assert_eq!(notes.len(), 4);
        assert!(notes[0].contains("question 2") && notes[0].contains("3 options"));
        assert!(notes[1].contains("question 3"));
        assert!(notes[2].contains("repeats"));
        assert!(notes[3].contains("no text"));
        assert_eq!(p.instructions.len(), 1, "blank instruction removed");
    }

    #[test]
    fn strips_letters_the_model_added_to_options() {
        assert_eq!(strip_option_label("(a) दिल्ली"), "दिल्ली");
        assert_eq!(strip_option_label("b) Mumbai"), "Mumbai");
        assert_eq!(strip_option_label("C. Kolkata"), "Kolkata");
        assert_eq!(strip_option_label("Delhi"), "Delhi");
        assert_eq!(strip_option_label("A."), "A.", "nothing after the letter");
        assert_eq!(
            strip_option_label("I am here"),
            "I am here",
            "a word, not a label"
        );
    }

    #[test]
    fn drops_questions_with_repeated_options() {
        // From a real qwen2.5:7b run: options (a) and (c) were identical.
        let mut p = paper(vec![question(
            "संधि के बाद कैसे लिखा जाता है?",
            &[
                "कुछ अक्षर छोड़कर लिखा जाता है",
                "दोनों अक्षर जोड़कर लिखा जाता है",
                "कुछ अक्षर  छोड़कर लिखा जाता है",
                "दोनों अक्षर अलग-अलग लिखा जाता है",
            ],
            1,
        )]);
        let notes = tidy(&mut p);
        assert!(p.questions.is_empty());
        assert!(notes[0].contains("options are the same"));
    }

    /// Ten questions with the right answer always first, like a model tends to do.
    fn lopsided_paper() -> Paper {
        paper(
            (0..10)
                .map(|n| {
                    question(
                        &format!("q{n}"),
                        &[&format!("right{n}"), "w1", "w2", "w3"],
                        0,
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn answers_are_spread_evenly_and_stay_correct() {
        let mut p = lopsided_paper();
        balance_answers(&mut p, 42);

        let mut per_position = [0; 4];
        for (n, q) in p.questions.iter().enumerate() {
            per_position[q.answer_index] += 1;
            // The answer moved, but it's still the same (right) text.
            assert_eq!(q.options[q.answer_index], format!("right{n}"));
            let mut sorted = q.options.clone();
            sorted.sort();
            assert_eq!(sorted.len(), 4, "no option lost or duplicated");
        }
        // 10 questions over 4 positions: two get 3, two get 2.
        let mut counts = per_position.to_vec();
        counts.sort();
        assert_eq!(counts, [2, 2, 3, 3]);
    }

    #[test]
    fn the_same_seed_gives_the_same_paper() {
        let (mut a, mut b, mut c) = (lopsided_paper(), lopsided_paper(), lopsided_paper());
        balance_answers(&mut a, 7);
        balance_answers(&mut b, 7);
        balance_answers(&mut c, 8);
        let answers = |p: &Paper| {
            p.questions
                .iter()
                .map(|q| q.answer_index)
                .collect::<Vec<_>>()
        };
        assert_eq!(answers(&a), answers(&b));
        assert_ne!(answers(&a), answers(&c), "a different seed differs");
    }

    #[test]
    fn order_dependent_questions_are_left_alone() {
        let all_above = question("q?", &["x", "y", "z", "उपर्युक्त सभी"], 3);
        let mut letter_in_explanation = question("q?", &["x", "y", "z", "w"], 1);
        letter_in_explanation.explanation = "Option (b) is right because...".into();
        let mut p = paper(vec![all_above.clone(), letter_in_explanation.clone()]);

        balance_answers(&mut p, 1);

        assert_eq!(p.questions[0], all_above);
        assert_eq!(p.questions[1], letter_in_explanation);
    }

    #[test]
    fn sets_hold_the_same_questions_in_different_orders() {
        let p = lopsided_paper();
        let sets = make_sets(&p, 4, 99);
        assert_eq!(sets.len(), 4);
        let labels: Vec<_> = sets.iter().map(|s| s.label.clone().unwrap()).collect();
        assert_eq!(labels, ["A", "B", "C", "D"]);

        let order = |set: &PaperSet| {
            set.questions
                .iter()
                .map(|q| q.question.clone())
                .collect::<Vec<_>>()
        };
        let original: Vec<String> = p.questions.iter().map(|q| q.question.clone()).collect();
        assert_eq!(order(&sets[0]), original, "set A keeps the model's order");
        for set in &sets[1..] {
            assert_ne!(order(set), original, "set {:?} is shuffled", set.label);
            let mut same = order(set);
            same.sort();
            let mut expected = original.clone();
            expected.sort();
            assert_eq!(same, expected, "no question lost or added");
        }
        // Every set still marks the right answer for every question.
        for set in &sets {
            for q in &set.questions {
                let n = q.question.trim_start_matches('q');
                assert_eq!(q.options[q.answer_index], format!("right{n}"));
            }
        }
    }

    #[test]
    fn one_set_has_no_label_and_counts_are_kept_in_range() {
        let p = lopsided_paper();
        let single = make_sets(&p, 1, 5);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].label, None);
        assert_eq!(make_sets(&p, 0, 5).len(), 1);
        assert_eq!(make_sets(&p, 9, 5).len(), MAX_SETS);
    }

    #[test]
    fn caps_very_long_papers() {
        let many = (0..40)
            .map(|n| question(&format!("q{n}"), &["1", "2", "3", "4"], 0))
            .collect();
        let mut p = paper(many);
        let notes = tidy(&mut p);
        assert_eq!(p.questions.len(), MAX_QUESTIONS);
        assert!(notes.last().unwrap().contains("first 30"));
    }

    #[test]
    fn language_names_are_normalised() {
        let mut p = paper(vec![question("q", &["1", "2", "3", "4"], 0)]);
        for (given, expected) in [
            ("hi", "hi"),
            ("Hindi", "hi"),
            ("english", "en"),
            ("xyz", "en"),
        ] {
            p.language = given.into();
            tidy(&mut p);
            assert_eq!(p.language, expected, "for {given:?}");
        }
    }
}
