//! Measures how long a context the model still handles well, by asking about facts that
//! are hidden in ever longer texts.

use std::fs;
use std::io::{self, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::chat::{self, ChatError, Message, Reply, ToolChoice};
use crate::config::Config;
use crate::context::{ASSUMED_CONTEXT_SIZE, highest_useful};
use crate::terminal;
use crate::trace::{Trace, Verbosity};

const FILE: &str = "calibration.json";
const FIRST_SIZE: usize = 16_000;
/// Longer than for a conversation, where the server has usually seen most of the text before.
const REPLY_TIMEOUT: Duration = Duration::from_secs(900);
/// Typical for English. Later texts use what the server reported for the one before.
const CHARS_PER_TOKEN: f64 = 4.5;
const QUESTIONS_OF_EACH_KIND: usize = 10;

#[derive(Debug, Error)]
pub enum CalibrationError {
    #[error("cannot read {FILE}")]
    Unreadable(#[source] io::Error),
    #[error("{FILE} is not valid, delete it to calibrate again")]
    Invalid(#[source] serde_json::Error),
}

/// Another server may run the same model with other settings, so the result is for both.
#[derive(Serialize, Deserialize)]
struct Calibration {
    base_url: String,
    model: String,
    tokens: usize,
}

fn read() -> Result<Vec<Calibration>, CalibrationError> {
    match fs::read_to_string(FILE) {
        Ok(contents) => serde_json::from_str(&contents).map_err(CalibrationError::Invalid),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(CalibrationError::Unreadable(error)),
    }
}

/// The size, in tokens, that was measured for this model.
pub fn saved(base_url: &str, model: &str) -> Result<Option<usize>, CalibrationError> {
    let found = read()?
        .into_iter()
        .find(|entry| entry.base_url == base_url && entry.model == model);
    Ok(found.map(|entry| entry.tokens))
}

fn save(config: &Config, tokens: usize) -> Result<()> {
    let mut entries = read()?;
    entries.retain(|entry| entry.base_url != config.base_url || entry.model != config.model);
    entries.push(Calibration {
        base_url: config.base_url.clone(),
        model: config.model.clone(),
        tokens,
    });
    let contents = serde_json::to_string_pretty(&entries)?;
    fs::write(FILE, contents + "\n").with_context(|| format!("cannot write {FILE}"))
}

pub async fn run(config: &Config) -> Result<()> {
    let sizes = sizes(config.context_size.unwrap_or(ASSUMED_CONTEXT_SIZE));
    let mut out = io::stdout();
    if config.context_size.is_none() {
        writeln!(
            out,
            "AGENT_CONTEXT_SIZE is not set, so this assumes that {ASSUMED_CONTEXT_SIZE} tokens fit."
        )?;
    }
    writeln!(
        out,
        "This asks {} about facts hidden in texts of up to {} tokens. It sends about {} tokens \
         in total, or twice as many for a size that needs a second try.",
        config.model,
        sizes.iter().max().unwrap_or(&0),
        sizes.iter().sum::<usize>()
    )?;
    if !terminal::confirm("Start?").await? {
        return Ok(());
    }

    let mut random = Random::from_clock();
    let mut chars_per_token = CHARS_PER_TOKEN;
    let mut last_good = None;
    for size in sizes {
        match passes(config, size, &mut chars_per_token, &mut random).await {
            Ok(Some(measured)) => last_good = Some(measured),
            Ok(None) => break,
            // At the first size this is more likely a wrong setting than a long context.
            Err(error) if last_good.is_none() => return Err(error),
            Err(error) => {
                writeln!(out, "{size} tokens: {error:#}")?;
                break;
            }
        }
    }
    let Some(last_good) = last_good else {
        bail!("the model already has trouble with the shortest text, so nothing was saved");
    };
    let tokens = last_good / 10 * 9;
    save(config, tokens)?;
    writeln!(
        out,
        "The model did well up to {last_good} tokens. Conversations are now summarized above \
         {tokens} tokens, or sooner if AGENT_CONTEXT_SIZE requires it. Saved in {FILE}."
    )?;
    Ok(())
}

/// Doubles up to the largest size at which a conversation would be summarized anyway.
fn sizes(context_size: usize) -> Vec<usize> {
    let largest = highest_useful(context_size);
    let mut sizes: Vec<usize> = std::iter::successors(Some(FIRST_SIZE), |size| Some(size * 2))
        .take_while(|&size| size < largest)
        .collect();
    sizes.push(largest);
    sizes
}

/// Returns the size of the text as the server counted it, if the model answered at least
/// nine in ten questions. A second try keeps a little bad luck from deciding the result.
async fn passes(
    config: &Config,
    size: usize,
    chars_per_token: &mut f64,
    random: &mut Random,
) -> Result<Option<usize>> {
    let (mut correct, mut asked) = (0, 0);
    for _ in 0..2 {
        let test = Test::new((size as f64 * *chars_per_token) as usize, random);
        let start = Instant::now();
        let (answers, tokens) = ask(config, &test.prompt).await?;
        if let Some(tokens) = tokens.filter(|&tokens| tokens > 0) {
            *chars_per_token = test.prompt.chars().count() as f64 / tokens as f64;
        }
        let measured = tokens.unwrap_or(size);
        let right = test.count_correct(&answers);
        correct += right;
        asked += test.towns.len();
        writeln!(
            io::stdout(),
            "{measured} tokens: {right} of {} correct, {:.0} s",
            test.towns.len(),
            start.elapsed().as_secs_f32()
        )?;
        if correct * 10 >= asked * 9 {
            return Ok(Some(measured));
        }
    }
    Ok(None)
}

async fn ask(config: &Config, prompt: &str) -> Result<(String, Option<usize>), ChatError> {
    let message = Message::User {
        content: prompt.to_string(),
    };
    let completion = chat::complete(
        config,
        &[message],
        &[],
        ToolChoice::Auto,
        REPLY_TIMEOUT,
        &mut Trace::new(Verbosity::Quiet),
    )
    .await?;
    match completion.reply {
        Reply::Answer(answer) => Ok((answer, completion.context_tokens)),
        Reply::ToolCalls { .. } => Err(ChatError::NoAnswer),
    }
}

/// A long text with questions about it, and the town that answers each question.
struct Test {
    prompt: String,
    towns: Vec<String>,
}

impl Test {
    /// Half of the questions need one fact, the others need two that are far apart. For
    /// every object there is a similar one elsewhere, so that a vague memory is not enough.
    fn new(chars: usize, random: &mut Random) -> Self {
        let mut names = Names::default();
        let mut facts = Vec::new();
        let mut questions = Vec::new();
        let mut objects = OBJECTS.to_vec();
        random.shuffle(&mut objects);
        for (number, object) in objects
            .into_iter()
            .take(2 * QUESTIONS_OF_EACH_KIND)
            .enumerate()
        {
            let mut colors = COLORS.to_vec();
            random.shuffle(&mut colors);
            for (position, color) in colors.into_iter().take(2).enumerate() {
                let town = names.next(random);
                let question = if number < QUESTIONS_OF_EACH_KIND {
                    facts.push(format!("The {color} {object} is kept in {town}."));
                    format!("In which town is the {color} {object} kept?")
                } else {
                    let person = names.next(random);
                    facts.push(format!("{person} looks after the {color} {object}."));
                    facts.push(format!("{person} has a house in {town}."));
                    format!(
                        "In which town does the person who looks after the {color} {object} \
                         have a house?"
                    )
                };
                if position == 0 {
                    questions.push((question, town));
                }
            }
        }
        random.shuffle(&mut facts);
        random.shuffle(&mut questions);

        let mut prompt = "Read this text. There are questions after it.\n\n".to_string();
        let start = prompt.len();
        for (number, fact) in facts.iter().enumerate() {
            // Spreads the facts evenly over the whole length.
            let until = start + chars * (number + 1) / (facts.len() + 1);
            random.fill(&mut prompt, until);
            prompt.push_str(fact);
            prompt.push(' ');
        }
        random.fill(&mut prompt, start + chars);
        prompt.push_str(
            "\n\nAnswer these questions from the text above. Reply with one line for each \
             question, such as \"3: Exampletown\", and nothing else.\n",
        );
        let mut towns = Vec::new();
        for (number, (question, town)) in questions.into_iter().enumerate() {
            prompt.push_str(&format!("{}: {question}\n", number + 1));
            towns.push(town);
        }
        Self { prompt, towns }
    }

    fn count_correct(&self, answers: &str) -> usize {
        let answer_to = |number: usize| {
            answers.lines().find_map(|line| {
                let line = line.trim_start_matches(|c: char| !c.is_ascii_digit());
                let digits = line.find(|c: char| !c.is_ascii_digit())?;
                (line[..digits].parse() == Ok(number)).then(|| &line[digits..])
            })
        };
        self.towns
            .iter()
            .enumerate()
            .filter(|(index, town)| {
                answer_to(index + 1).is_some_and(|answer| answer.contains(town.as_str()))
            })
            .count()
    }
}

const COLORS: [&str; 6] = ["red", "blue", "green", "yellow", "white", "black"];
const OBJECTS: [&str; 24] = [
    "lantern",
    "compass",
    "violin",
    "kettle",
    "ladder",
    "mirror",
    "saddle",
    "anchor",
    "drum",
    "clock",
    "globe",
    "basket",
    "bicycle",
    "telescope",
    "umbrella",
    "chessboard",
    "suitcase",
    "candlestick",
    "typewriter",
    "wheelbarrow",
    "accordion",
    "hourglass",
    "teapot",
    "canoe",
];
const WHO: [&str; 12] = [
    "The baker",
    "A neighbour",
    "The old teacher",
    "One of the farmers",
    "The new librarian",
    "A traveller",
    "The committee",
    "My aunt",
    "The gardener",
    "A group of students",
    "The postman",
    "Somebody from the council",
];
const DID: [&str; 12] = [
    "talked about",
    "complained about",
    "wrote a letter about",
    "forgot about",
    "read about",
    "asked about",
    "laughed about",
    "made a drawing of",
    "took notes on",
    "had doubts about",
    "gave a speech on",
    "wanted to know more about",
];
const WHAT: [&str; 14] = [
    "the weather",
    "the price of bread",
    "the summer fair",
    "the broken bridge",
    "the late train",
    "the school play",
    "the harvest",
    "the road works",
    "the choir",
    "the empty shop",
    "the football match",
    "the new menu",
    "the noise at night",
    "the old mill",
];
const WHEN: [&str; 12] = [
    "on Monday",
    "after lunch",
    "before the rain came",
    "during the meeting",
    "last week",
    "in the evening",
    "at the market",
    "without much success",
    "for most of the morning",
    "while waiting in line",
    "as usual",
    "for the second time",
];

/// Invented names, so that the model cannot guess them. No name is part of another.
#[derive(Default)]
struct Names {
    used: Vec<String>,
}

impl Names {
    fn next(&mut self, random: &mut Random) -> String {
        const START: [&str; 12] = [
            "Bar", "Cel", "Dor", "Fen", "Gal", "Hes", "Jun", "Kor", "Lam", "Mir", "Pel", "Tov",
        ];
        const MIDDLE: [&str; 8] = ["a", "e", "i", "o", "u", "ani", "ore", "ulu"];
        const END: [&str; 8] = ["bek", "dan", "fil", "gost", "lin", "mar", "rup", "sten"];
        loop {
            let name = [random.pick(&START), random.pick(&MIDDLE), random.pick(&END)].concat();
            if !self.used.contains(&name) {
                self.used.push(name.clone());
                return name;
            }
        }
    }
}

/// Random enough to vary the texts (xorshift).
struct Random(u64);

impl Random {
    fn from_clock() -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        Self(now.map_or(1, |time| time.as_nanos() as u64) | 1)
    }

    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 16) % limit as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for last in (1..items.len()).rev() {
            items.swap(last, self.below(last + 1));
        }
    }

    /// Adds sentences that have nothing to do with the facts, up to this length.
    fn fill(&mut self, text: &mut String, length: usize) {
        while text.len() < length {
            let words = [&WHO[..], &DID, &WHAT, &WHEN].map(|items| self.pick(items));
            text.push_str(&words.join(" "));
            text.push_str(if self.below(8) == 0 { ".\n\n" } else { ". " });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_the_size_up_to_most_of_the_context() {
        assert_eq!(sizes(128_000), [16_000, 32_000, 64_000, 102_400]);
        assert_eq!(sizes(20_000), [16_000]);
        assert_eq!(sizes(5_000), [4_000]);
    }

    #[test]
    fn spreads_the_facts_over_a_text_of_the_requested_length() {
        let test = Test::new(60_000, &mut Random(7));

        let length = test.prompt.len();
        assert!((60_000..63_000).contains(&length), "{length}");
        assert_eq!(test.towns.len(), 20);
        let positions: Vec<usize> = test
            .prompt
            .match_indices(" is kept in ")
            .chain(test.prompt.match_indices(" has a house in "))
            .map(|(position, _)| position)
            .collect();
        assert_eq!(positions.len(), 40);
        for part in 0..5 {
            let range = part * 12_000..(part + 1) * 12_000;
            assert!(positions.iter().any(|position| range.contains(position)));
        }
    }

    #[test]
    fn counts_only_the_right_town_at_the_right_number() {
        let test = Test {
            prompt: String::new(),
            towns: ["Barabek", "Celodan", "Dorifil"].map(String::from).to_vec(),
        };

        assert_eq!(test.count_correct("1: Barabek\n2: Celodan\n3: Dorifil"), 3);
        assert_eq!(
            test.count_correct("Sure:\n**1**: Barabek\n- 2. Celodan."),
            2
        );
        assert_eq!(test.count_correct("1: Celodan\n2: Barabek\n13: Dorifil"), 0);
        assert_eq!(test.count_correct(""), 0);
    }
}
