use std::collections::HashMap;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use proteus_contracts::app_protocol::AppPendingRequests;
use proteus_contracts::contracts::{
    UserInputAnswer, UserInputQuestion, UserInputRequest, UserInputResponse,
};

use super::{Chat, question_card::QuestionControl};
use crate::ui::kit;

/// The dock supplies the first question; the card supplies its current page.
/// Check for blank captions without trimming the text that will be shown.
pub(super) fn question_title(
    request: &UserInputRequest,
    question: Option<&UserInputQuestion>,
) -> SharedString {
    request
        .title
        .as_deref()
        .into_iter()
        .chain(question.map(|question| question.header.as_str()))
        .find(|title| !title.trim().is_empty())
        .map(SharedString::from)
        .unwrap_or_else(|| SharedString::new_static("Вопрос"))
}

/// Answers being composed for pending `request_user_input` calls, one
/// question of a request on screen at a time.
#[derive(Default)]
pub(super) struct UserInputDrafts {
    requests: HashMap<String, RequestDraft>,
}

#[derive(Default)]
struct RequestDraft {
    page: usize,
    questions: HashMap<String, QuestionDraft>,
}

#[derive(Default)]
struct QuestionDraft {
    selected: Vec<String>,
    text: Option<(Entity<InputState>, Subscription)>,
}

impl UserInputDrafts {
    /// Drops drafts of requests the server no longer waits for.
    pub fn retain(&mut self, pending: &AppPendingRequests) {
        self.requests.retain(|id, _| {
            pending
                .user_inputs
                .iter()
                .any(|request| request.request_id == *id)
        });
    }

    /// The question of `request` on screen.
    pub fn page(&self, request: &UserInputRequest) -> usize {
        let last = request.questions.len().saturating_sub(1);
        self.requests
            .get(&request.request_id)
            .map_or(0, |draft| draft.page.min(last))
    }

    pub fn set_page(&mut self, request: &str, page: usize) {
        if let Some(draft) = self.requests.get_mut(request) {
            draft.page = page;
        } else {
            self.requests.insert(
                request.to_owned(),
                RequestDraft {
                    page,
                    ..Default::default()
                },
            );
        }
    }

    fn question(&self, request: &str, question: &str) -> Option<&QuestionDraft> {
        self.requests.get(request)?.questions.get(question)
    }

    fn question_entry(&mut self, request: &str, question: &str) -> &mut QuestionDraft {
        self.requests
            .entry(request.to_owned())
            .or_default()
            .questions
            .entry(question.to_owned())
            .or_default()
    }

    pub fn is_selected(&self, request: &str, question: &str, label: &str) -> bool {
        self.question(request, question)
            .is_some_and(|draft| draft.selected.iter().any(|selected| selected == label))
    }

    pub fn toggle(&mut self, request: &str, question: &str, label: &str, multi_select: bool) {
        let labels = &mut self.question_entry(request, question).selected;
        match labels.iter().position(|selected| selected == label) {
            Some(index) => {
                labels.remove(index);
            }
            None if multi_select => labels.push(label.to_owned()),
            None => *labels = vec![label.to_owned()],
        }
    }

    /// Forgets the answer to one question, e.g. when it is skipped.
    pub fn clear(&mut self, request: &str, question: &str, window: &mut Window, cx: &mut App) {
        let Some(questions) = self
            .requests
            .get_mut(request)
            .map(|draft| &mut draft.questions)
        else {
            return;
        };
        if let Some(draft) = questions.get_mut(question) {
            if let Some((input, _)) = &draft.text {
                draft.selected = Vec::new();
                input.update(cx, |input, cx| input.set_value("", window, cx));
            } else {
                questions.remove(question);
            }
        }
    }

    /// The free-text answer field; Enter in it moves on like "Далее".
    pub fn text_input(
        &mut self,
        request: &str,
        question: &str,
        secret: bool,
        window: &mut Window,
        cx: &mut Context<Chat>,
    ) -> Entity<InputState> {
        if let Some((input, _)) = self
            .question(request, question)
            .and_then(|draft| draft.text.as_ref())
        {
            return input.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Или напишите свой ответ")
                .masked(secret)
        });
        let request_id = request.to_owned();
        let question_id = question.to_owned();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |chat, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => chat.control_shown_question(
                    &request_id,
                    &question_id,
                    QuestionControl::Next,
                    window,
                    cx,
                ),
                _ => {}
            },
        );
        self.question_entry(request, question).text = Some((input.clone(), subscription));
        input
    }

    pub fn is_answered(&self, request: &str, question: &str, cx: &App) -> bool {
        self.question(request, question).is_some_and(|draft| {
            !draft.selected.is_empty()
                || draft
                    .text
                    .as_ref()
                    .is_some_and(|(input, _)| !input.read(cx).is_blank())
        })
    }

    /// The answered questions; skipped ones are left out.
    pub fn response(&self, request: &UserInputRequest, cx: &App) -> UserInputResponse {
        let answers = request
            .questions
            .iter()
            .filter_map(|question| {
                let draft = self.question(&request.request_id, &question.id)?;
                let mut values = draft.selected.clone();
                if let Some((input, _)) = &draft.text {
                    let text = kit::trimmed_input(input.read(cx));
                    if !text.is_empty() {
                        values.push(text);
                    }
                }
                (!values.is_empty()).then(|| (question.id.clone(), UserInputAnswer::new(values)))
            })
            .collect();
        UserInputResponse::new(answers)
    }
}
