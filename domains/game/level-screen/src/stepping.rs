//! The game on a stack of its own, so that a script can stand still in the middle of a step.
//!
//! Everything that runs scripts goes through [`Engine::run`]. Mostly it hands the game back at once.
//! If a script stops at a breakpoint, the game stays where it is, half way through its step, and the
//! Studio goes on. Both run on the same thread, one at a time, so nothing in the game has to be made
//! for several.

use std::cell::Cell;
use std::rc::Rc;

use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult, Yielder};
use game_runtime::world::{Game, GameOptions, Project};
use game_script::debug::{Debugger, Go, Shown, Stop};
use game_script::{Fault, ReloadReport};
use script_screen::{Halt, Question};

/// Room for a step of the game. Only what is used of it takes memory.
const STACK: usize = 16 * 1024 * 1024;

/// Something that the game does, and in which its scripts run.
pub enum Work {
    Start(Box<Project>, Box<GameOptions>),
    /// So many seconds go by.
    Frame(Box<Game>, f64),
    Step(Box<Game>),
    Reload(Box<Game>, String, String),
}

/// How it went.
pub enum Done {
    Started(Result<Box<Game>, String>),
    Ran(Box<Game>, Result<(), String>),
    Reloaded(Box<Game>, Result<ReloadReport, Box<Fault>>),
}

pub enum Outcome {
    Done(Done),
    Halted(Halt),
}

enum Order {
    Work(Work),
    Ask(Question),
    Go(Go),
    End,
}

enum Report {
    Done(Done),
    Halted(Halt),
    Answer(Result<Vec<Shown>, String>),
}

type Fiber = Coroutine<Order, Report, ()>;

pub struct Engine {
    fiber: Fiber,
    debugger: Rc<Debugger>,
    halted: bool,
}

fn answer(stop: &mut Stop<'_>, question: Question) -> Result<Vec<Shown>, String> {
    Ok(match question {
        Question::Locals(frame) => stop.locals(&frame),
        Question::Outer(frame) => stop.outer(&frame),
        Question::Globals(frame) => stop.globals(&frame),
        Question::Inside(what) => stop.inside(what),
        Question::Value(frame, text) => vec![stop.evaluate(&frame, &text)?],
        Question::Set(frame, slot, text) => {
            stop.set(&frame, slot, &text)?;
            Vec::new()
        }
    })
}

fn work(work: Work) -> Done {
    match work {
        Work::Start(project, options) => Done::Started(Game::new(*project, *options).map(Box::new)),
        Work::Frame(mut game, seconds) => {
            let ran = game.frame(seconds).map(|_| ());
            Done::Ran(game, ran)
        }
        Work::Step(mut game) => {
            let ran = game.step();
            Done::Ran(game, ran)
        }
        Work::Reload(mut game, path, source) => {
            let report = game.reload_script(&path, &source);
            Done::Reloaded(game, report)
        }
    }
}

/// Waits with a script that stands still until somebody says how it goes on.
fn wait(yielder: &Yielder<Order, Report>, stop: &mut Stop<'_>) -> Go {
    let frames = stop.frames();
    if frames.is_empty() {
        return Go::On;
    }
    let mut report = Report::Halted(Halt {
        why: stop.why().clone(),
        entity: stop.entity(),
        name: stop.name(),
        frames,
    });
    loop {
        report = match yielder.suspend(report) {
            Order::Ask(question) => Report::Answer(answer(stop, question)),
            Order::Go(go) => return go,
            // `Engine` gives no work before this is over.
            Order::Work(_) | Order::End => return Go::On,
        };
    }
}

fn body(debugger: &Rc<Debugger>, yielder: &Yielder<Order, Report>, first: Order) {
    let place: *const Yielder<Order, Report> = yielder;
    // Whoever calls the game from outside of this stack cannot be left waiting.
    let working = Rc::new(Cell::new(false));
    let inside = working.clone();
    debugger.on_stop(move |stop| {
        if !inside.get() {
            return Go::On;
        }
        // SAFETY: `inside` is only true below, while `body` runs and holds the reference.
        wait(unsafe { &*place }, stop)
    });
    let mut order = first;
    while let Order::Work(todo) = order {
        working.set(true);
        let done = work(todo);
        working.set(false);
        order = yielder.suspend(Report::Done(done));
    }
    debugger.let_go();
}

impl Engine {
    pub fn new(debugger: &Rc<Debugger>) -> Result<Self, String> {
        let stack = DefaultStack::new(STACK).map_err(|error| error.to_string())?;
        let known = debugger.clone();
        Ok(Self {
            fiber: Coroutine::with_stack(stack, move |yielder, first| body(&known, yielder, first)),
            debugger: debugger.clone(),
            halted: false,
        })
    }

    /// Does something with the game. Not while a script stands still.
    pub fn run(&mut self, work: Work) -> Result<Outcome, String> {
        if self.halted {
            return Err("a script of the game stands still".to_owned());
        }
        self.tell(Order::Work(work))
    }

    /// Lets the script go on that stands still.
    pub fn go(&mut self, go: Go) -> Result<Outcome, String> {
        if !self.halted {
            return Err("no script stands still".to_owned());
        }
        self.halted = false;
        self.tell(Order::Go(go))
    }

    pub fn ask(&mut self, question: Question) -> Result<Vec<Shown>, String> {
        if !self.halted {
            return Err("the game runs".to_owned());
        }
        match self.fiber.resume(Order::Ask(question)) {
            CoroutineResult::Yield(Report::Answer(answer)) => answer,
            _ => Err("the game is over".to_owned()),
        }
    }

    fn tell(&mut self, order: Order) -> Result<Outcome, String> {
        match self.fiber.resume(order) {
            CoroutineResult::Yield(Report::Done(done)) => Ok(Outcome::Done(done)),
            CoroutineResult::Yield(Report::Halted(halt)) => {
                self.halted = true;
                Ok(Outcome::Halted(halt))
            }
            _ => Err("the game is over".to_owned()),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Its stack must not be taken away from below the interpreter. The step ends as it would
        // have, without another stop, and the game goes with it.
        self.debugger.let_go();
        if self.fiber.started() && !self.fiber.done() {
            if self.halted {
                drop(self.fiber.resume(Order::Go(Go::On)));
            }
            if !self.fiber.done() {
                drop(self.fiber.resume(Order::End));
            }
        }
    }
}
