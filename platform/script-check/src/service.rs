//! The checker on a thread beside the interface.

use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;

use game_script::is_tool;

use crate::{Checker, Completions, Hover, Place, Problem, Range, SignatureHelp, Target, Token};

/// Room for the deepest scripts that the checker accepts. Only what is used takes memory.
pub(crate) const STACK: usize = 128 * 1024 * 1024;

/// A question about a place in a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Complete,
    Hover,
    Signature,
    Definition,
    Uses,
    /// To the given name.
    Rename(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Completions(Completions),
    Hover(Option<Hover>),
    Signature(Option<SignatureHelp>),
    Definition(Option<Target>),
    Uses(Vec<(String, Range)>),
    Rename(Result<Vec<Range>, String>),
}

/// A question that was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// As [`Service::ask`] returned it.
    pub ticket: u64,
    pub script: String,
    pub at: Place,
    pub answer: Answer,
}

/// What there is to know since the last time.
#[derive(Clone, Debug, Default)]
pub struct News {
    /// The problems of every script that was checked again. An empty list is good news.
    pub problems: Vec<(String, Vec<Problem>)>,
    pub answers: Vec<Asked>,
    /// Settings that are wrong, by their folders.
    pub settings: Vec<(String, String)>,
    /// Why there is no checker at all.
    pub failed: Option<String>,
}

enum Order {
    Script(String, Option<String>),
    Settings(String, Option<String>),
    /// Check this one before the others.
    First(String),
    Ask(u64, String, Place, Ask),
}

enum Said {
    Checked(Vec<(String, Vec<Problem>)>),
    Answer(Asked),
    Settings(String, String),
    /// Nothing is left to check, after this many orders.
    Idle(u64),
    Ready(Token),
    Failed(String),
}

/// Checks scripts on its own thread. Nothing here waits for it.
pub struct Service {
    orders: Option<Sender<Order>>,
    said: Receiver<Said>,
    thread: Option<JoinHandle<()>>,
    /// One for each checker.
    tokens: Vec<Token>,
    tickets: u64,
    sent: u64,
    done: u64,
    failed: bool,
}

impl Service {
    /// `wake` is called from the other thread when there is news. `tools` makes what the scripts in
    /// [`game_script::TOOL_FOLDER`] can use, once there is one; see [`Checker::for_tools`].
    pub fn new(
        wake: impl Fn() + Send + 'static,
        tools: impl FnOnce() -> String + Send + 'static,
    ) -> Self {
        let (orders, taken) = channel();
        let (say, said) = channel();
        let thread = std::thread::Builder::new()
            .name("script check".to_owned())
            .stack_size(STACK)
            .spawn(move || Worker::run(&taken, &say, &wake, Box::new(tools)));
        Self {
            failed: thread.is_err(),
            orders: Some(orders),
            said,
            thread: thread.ok(),
            tokens: Vec::new(),
            tickets: 0,
            sent: 0,
            done: 0,
        }
    }

    fn send(&mut self, order: Order) {
        self.sent += 1;
        if let Some(orders) = &self.orders {
            // It ended only if it could not start, which `News::failed` told.
            let _ = orders.send(order);
        }
    }

    /// Adds or changes a script, by its path in the project. `None` once it is gone.
    pub fn set(&mut self, path: &str, text: Option<String>) {
        self.send(Order::Script(path.to_owned(), text));
        // What is checked now is old. The thread takes the order first, and then checks again.
        self.tokens.iter().for_each(Token::cancel);
    }

    /// Sets the `.luaurc` of a folder, which is "" or ends with a slash.
    pub fn set_settings(&mut self, folder: &str, text: Option<String>) {
        self.send(Order::Settings(folder.to_owned(), text));
    }

    /// The script that a person looks at is checked before the others.
    pub fn look_at(&mut self, path: &str) {
        self.send(Order::First(path.to_owned()));
    }

    /// Asks about a place. Of several questions of one kind only the last is answered.
    pub fn ask(&mut self, path: &str, at: Place, ask: Ask) -> u64 {
        self.tickets += 1;
        self.send(Order::Ask(self.tickets, path.to_owned(), at, ask));
        self.tickets
    }

    /// Whether there is still something to check or answer.
    pub fn is_busy(&self) -> bool {
        !self.failed && self.done < self.sent
    }

    /// What was found out since the last call.
    pub fn news(&mut self) -> News {
        let mut news = News::default();
        while let Ok(said) = self.said.try_recv() {
            self.take(said, &mut news);
        }
        news
    }

    /// Waits until everything is checked, for tools and tests.
    pub fn wait(&mut self) -> News {
        let mut news = self.news();
        while self.is_busy() {
            match self.said.recv() {
                Ok(said) => self.take(said, &mut news),
                Err(_) => self.failed = true,
            }
        }
        news
    }

    fn take(&mut self, said: Said, news: &mut News) {
        match said {
            Said::Checked(list) => {
                // Only the latest of each script counts.
                for (path, problems) in list {
                    news.problems.retain(|(old, _)| *old != path);
                    news.problems.push((path, problems));
                }
            }
            Said::Answer(answer) => news.answers.push(answer),
            Said::Settings(folder, problem) => news.settings.push((folder, problem)),
            Said::Idle(orders) => self.done = orders,
            Said::Ready(token) => self.tokens.push(token),
            Said::Failed(problem) => {
                self.failed = true;
                news.failed = Some(problem);
            }
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.orders = None;
        self.tokens.iter().for_each(Token::cancel);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type MakeApi = Box<dyn FnOnce() -> String + Send>;

struct Worker<'a> {
    /// For the scripts of the game. It does not know the tools.
    checker: Checker,
    /// For the tools, once there is one. It knows all scripts, because tools can use the modules of
    /// the game.
    tools: Option<Checker>,
    make: Option<MakeApi>,
    settings: BTreeMap<String, Option<String>>,
    orders: &'a Receiver<Order>,
    first: Option<String>,
    questions: VecDeque<(u64, String, Place, Ask)>,
    taken: u64,
    closed: bool,
}

impl Worker<'_> {
    fn run(orders: &Receiver<Order>, say: &Sender<Said>, wake: &(impl Fn() + Send), make: MakeApi) {
        let tell = |said: Said| {
            // Nobody listens any more once the service is dropped.
            let _ = say.send(said);
            wake();
        };
        let checker = match Checker::new() {
            Ok(checker) => checker,
            Err(problem) => return tell(Said::Failed(problem)),
        };
        tell(Said::Ready(checker.token()));
        let mut worker = Worker {
            checker,
            tools: None,
            make: Some(make),
            settings: BTreeMap::new(),
            orders,
            first: None,
            questions: VecDeque::new(),
            taken: 0,
            closed: false,
        };
        let mut unchecked: Vec<String> = Vec::new();
        // How many orders there were when everything was done the last time.
        let mut told = 0;
        loop {
            // Orders first, because they can make the rest needless.
            let done = unchecked.is_empty() && told == worker.taken;
            let changed = worker.take_orders(&tell, done);
            if worker.closed {
                return;
            }
            if changed {
                unchecked = worker.unchecked();
            }
            if let Some((ticket, script, at, ask)) = worker.questions.pop_front() {
                let answer = worker.answer(&script, at, ask);
                let checked = worker.of(&script).take_checked();
                let checked = of_its_kind(&script, checked);
                if !checked.is_empty() {
                    unchecked.retain(|path| !checked.iter().any(|(done, _)| done == path));
                    tell(Said::Checked(checked));
                }
                tell(Said::Answer(Asked {
                    ticket,
                    script,
                    at,
                    answer,
                }));
                continue;
            }
            let first = worker.first.as_ref();
            let next = first.and_then(|first| unchecked.iter().position(|path| path == first));
            if unchecked.is_empty() {
                if told != worker.taken {
                    told = worker.taken;
                    tell(Said::Idle(told));
                }
                continue;
            }
            let path = unchecked.swap_remove(next.unwrap_or(0));
            let checked = worker.of(&path).check(&path);
            let checked = of_its_kind(&path, checked);
            unchecked.retain(|path| !checked.iter().any(|(done, _)| done == path));
            if checked.is_empty() {
                // It was stopped, because orders came.
                unchecked = worker.unchecked();
                let known = worker.of(&path).text(&path).is_some();
                debug_assert!(known || !unchecked.contains(&path));
            } else {
                tell(Said::Checked(checked));
            }
        }
    }

    /// Takes all orders there are. Waits for one if there is nothing else to do. Returns whether
    /// scripts changed.
    fn take_orders(&mut self, tell: &dyn Fn(Said), idle: bool) -> bool {
        let mut changed = false;
        let mut texts: BTreeMap<String, Option<String>> = BTreeMap::new();
        loop {
            let wait = idle && !changed && texts.is_empty() && self.questions.is_empty();
            let order = match wait {
                true => self.orders.recv().map_err(|_| TryRecvError::Disconnected),
                false => self.orders.try_recv(),
            };
            let order = match order {
                Ok(order) => order,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.closed = true;
                    return false;
                }
            };
            self.taken += 1;
            match order {
                // Of many keystrokes only the last text counts.
                Order::Script(path, text) => {
                    texts.insert(path, text);
                }
                Order::Settings(folder, text) => {
                    changed = true;
                    if let Some(tools) = &mut self.tools {
                        // The other one says what is wrong with them.
                        let _ = tools.set_settings(&folder, text.as_deref());
                    }
                    let problem = self.checker.set_settings(&folder, text.as_deref());
                    self.settings.insert(folder.clone(), text);
                    if let Err(problem) = problem {
                        tell(Said::Settings(folder, problem));
                    }
                }
                Order::First(path) => {
                    self.first = Some(path);
                    changed = true;
                }
                Order::Ask(ticket, path, at, ask) => {
                    let kind = std::mem::discriminant(&ask);
                    let same =
                        |old: &(u64, String, Place, Ask)| std::mem::discriminant(&old.3) == kind;
                    self.questions.retain(|old| !same(old));
                    self.questions.push_back((ticket, path, at, ask));
                }
            }
        }
        changed |= !texts.is_empty();
        for (path, text) in texts {
            if is_tool(&path) && text.is_some() {
                self.begin_tools(tell);
            }
            if let Some(tools) = &mut self.tools {
                tools.set(&path, text.as_deref());
            }
            if !is_tool(&path) {
                self.checker.set(&path, text.as_deref());
            }
        }
        changed
    }

    fn begin_tools(&mut self, tell: &dyn Fn(Said)) {
        let Some(make) = self.make.take() else {
            return;
        };
        let mut tools = match Checker::for_tools(make()) {
            Ok(tools) => tools,
            Err(problem) => return tell(Said::Failed(problem)),
        };
        for (folder, text) in &self.settings {
            let _ = tools.set_settings(folder, text.as_deref());
        }
        for (path, text) in &self.checker.texts {
            tools.set(path, Some(text));
        }
        tell(Said::Ready(tools.token()));
        self.tools = Some(tools);
    }

    /// The checker that knows what a script can use.
    fn of(&mut self, path: &str) -> &mut Checker {
        match &mut self.tools {
            Some(tools) if is_tool(path) => tools,
            _ => &mut self.checker,
        }
    }

    fn unchecked(&self) -> Vec<String> {
        let mut all = self.checker.unchecked();
        if let Some(tools) = &self.tools {
            all.extend(tools.unchecked().into_iter().filter(|path| is_tool(path)));
        }
        all
    }

    fn answer(&mut self, script: &str, at: Place, ask: Ask) -> Answer {
        let checker = self.of(script);
        match ask {
            Ask::Complete => Answer::Completions(checker.complete(script, at)),
            Ask::Hover => Answer::Hover(checker.hover(script, at)),
            Ask::Signature => Answer::Signature(checker.signature(script, at)),
            Ask::Definition => Answer::Definition(checker.definition(script, at)),
            Ask::Uses => Answer::Uses(checker.uses(script, at)),
            Ask::Rename(to) => Answer::Rename(checker.rename(script, at, &to)),
        }
    }
}

/// Without what one checker found out about the scripts of the other.
fn of_its_kind(
    path: &str,
    checked: impl IntoIterator<Item = (String, Vec<Problem>)>,
) -> Vec<(String, Vec<Problem>)> {
    let tool = is_tool(path);
    let mut checked: Vec<_> = checked.into_iter().collect();
    checked.retain(|(path, _)| is_tool(path) == tool);
    checked
}
