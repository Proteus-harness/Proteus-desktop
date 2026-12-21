use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::contracts::UserInputRequest;

use super::Chat;
use super::actions::AnswerAction;
use super::activity_dock::ActivityId;
use super::requests::panel_card;
use super::user_input::{UserInputDrafts, question_title};
use crate::ui::kit;
use crate::ui::kit::Hint as _;
use crate::ui::kit::Pressable as _;

pub(super) enum QuestionControl {
    Page(usize),
    Skip,
    Next,
}

enum OptionTarget<'a> {
    Digit(usize),
    Row {
        request: &'a str,
        question: &'a str,
        label: &'a str,
    },
}

impl UserInputDrafts {
    /// A `request_user_input` call, one question at a time: options with
    /// their numbers, a free answer, skipping and paging.
    pub(super) fn render_user_input(
        &mut self,
        request: &UserInputRequest,
        window: &mut Window,
        cx: &mut Context<Chat>,
    ) -> AnyElement {
        let muted_foreground = cx.theme().muted_foreground;
        let count = request.questions.len();
        let page = self.page(request);
        let Some(question) = request.questions.get(page) else {
            return div().into_any_element();
        };
        let rid = SharedString::from(&request.request_id);
        let last = page + 1 == count;
        let answered = self.is_answered(&rid, &question.id, cx);
        let input = self.text_input(&rid, &question.id, question.is_secret, window, cx);
        let title = question_title(request, Some(question));
        let qid = SharedString::from(&question.id);

        let pager = (count > 1).then(|| {
            let (back, next) = (rid.clone(), rid.clone());
            let (back_question, next_question) = (qid.clone(), qid.clone());
            h_flex()
                .gap_1()
                .text_xs()
                .text_color(muted_foreground)
                .child(
                    kit::button(SharedString::from(format!("question-back-{rid}")))
                        .icon(IconName::ChevronLeft)
                        .quiet(cx)
                        .xsmall()
                        .disabled(page == 0)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.control_shown_question(
                                &back,
                                &back_question,
                                QuestionControl::Page(page.saturating_sub(1)),
                                window,
                                cx,
                            );
                        })),
                )
                .child(format!("{} из {count}", page + 1))
                .child(
                    kit::button(SharedString::from(format!("question-next-{rid}")))
                        .icon(IconName::ChevronRight)
                        .quiet(cx)
                        .xsmall()
                        .disabled(last)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.control_shown_question(
                                &next,
                                &next_question,
                                QuestionControl::Page(page + 1),
                                window,
                                cx,
                            );
                        })),
                )
        });
        let close_id = rid.clone();
        let header = h_flex()
            .gap_2()
            .text_sm()
            .child(
                Icon::new(Lucide::MessageCircleQuestionMark)
                    .small()
                    .tone(IconTone::Muted),
            )
            .child(div().flex_1().min_w_0().font_medium().child(title))
            .children(pager)
            .child(
                kit::button(SharedString::from(format!("question-close-{rid}")))
                    .icon(IconName::Close)
                    .hint("Закрыть без ответа", cx)
                    .quiet(cx)
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.submit_user_input(&close_id, AnswerAction::Dismiss, cx);
                        this.focus(window, cx);
                    })),
            );

        let options = (!question.options.is_empty()).then(|| {
            v_flex().gap_0p5().children(
                question.options.iter().enumerate().map(|(ix, option)| {
                    self.render_option(rid.clone(), qid.clone(), ix, option, cx)
                }),
            )
        });

        let (skip, go) = (rid.clone(), rid.clone());
        let (skip_question, go_question) = (qid.clone(), qid);
        let footer = h_flex()
            .gap_2()
            .child(Icon::new(Lucide::Pencil).xsmall().tone(IconTone::Muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&input).appearance(false).small()),
            )
            .child(
                kit::button(SharedString::from(format!("question-skip-{rid}")))
                    .faded_label("Пропустить")
                    .small()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.control_shown_question(
                            &skip,
                            &skip_question,
                            QuestionControl::Skip,
                            window,
                            cx,
                        )
                    })),
            )
            .child(
                kit::button(SharedString::from(format!("question-go-{rid}")))
                    .faded_label(if last {
                        "Отправить"
                    } else {
                        "Далее"
                    })
                    .primary()
                    .small()
                    .disabled(!answered)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.control_shown_question(
                            &go,
                            &go_question,
                            QuestionControl::Next,
                            window,
                            cx,
                        )
                    })),
            );

        let prompt = SharedString::from(&question.question);
        panel_card(cx)
            .child(header)
            .child(div().text_sm().child(prompt))
            .children(options)
            .child(footer)
            .into_any_element()
    }

    fn render_option(
        &self,
        rid: SharedString,
        question_id: SharedString,
        ix: usize,
        option: &proteus_contracts::contracts::UserInputQuestionOption,
        cx: &mut Context<Chat>,
    ) -> AnyElement {
        let theme = cx.theme();
        let label = SharedString::from(&option.label);
        let selected = self.is_selected(&rid, &question_id, &label);
        let badge = div()
            .flex_none()
            .size_5()
            .flex()
            .items_center()
            .justify_center()
            .frame(cx)
            .text_xs()
            .bg(theme.secondary)
            .text_color(theme.muted_foreground)
            .child((ix + 1).to_string());
        h_flex()
            .id(SharedString::from(format!(
                "answer-{rid}-{question_id}-{ix}"
            )))
            .gap_3()
            .px_2()
            .py_1p5()
            .rounded(theme.radius)
            .cursor_pointer()
            .pressable(cx)
            .when(selected, |row| row.bg(theme.tokens.sidebar_accent))
            // Register hover on selected rows too, so pointer leave keeps
            // tracking when the row is later unselected.
            .hover(|row| {
                if selected {
                    row
                } else {
                    row.bg(theme.tokens.list_hover)
                }
            })
            .child(badge)
            .child(
                v_flex()
                    .min_w_0()
                    .child(div().text_sm().child(label.clone()))
                    .children((!option.description.trim().is_empty()).then(|| {
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(&option.description))
                    })),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_shown_option(
                    OptionTarget::Row {
                        request: &rid,
                        question: &question_id,
                        label: &label,
                    },
                    cx,
                );
            }))
            .into_any_element()
    }
}

impl Chat {
    /// Controls retained by a mouse click or text-input event belong to the
    /// same live request and question that produced them, not the new page.
    pub(super) fn control_shown_question(
        &mut self,
        rid: &str,
        qid: &str,
        control: QuestionControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.activity_dock.selected(), Some(ActivityId::Question(id)) if id == rid)
            || !self.user_input_request(rid).is_some_and(|request| {
                request
                    .questions
                    .get(self.user_input.page(request))
                    .is_some_and(|question| question.id == qid)
            })
        {
            return;
        }
        match control {
            QuestionControl::Page(page) => {
                self.user_input.set_page(rid, page);
                cx.notify();
            }
            QuestionControl::Skip => self.skip_question(rid, window, cx),
            QuestionControl::Next => self.next_question(rid, window, cx),
        }
    }

    /// "Далее": the next question, or sending after the last one. An
    /// unanswered question stays.
    pub(super) fn next_question(&mut self, rid: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.user_input_request(rid) else {
            return;
        };
        let page = self.user_input.page(request);
        let Some(question) = request.questions.get(page) else {
            return;
        };
        if !self.user_input.is_answered(rid, &question.id, cx) {
            return;
        }
        let count = request.questions.len();
        self.advance(rid, page, count, cx);
        if page + 1 >= count {
            self.focus(window, cx);
        }
    }

    /// A digit typed into the empty composer picks that option of the open
    /// question, as its number badge shows.
    pub(super) fn pick_option(
        &mut self,
        digit: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let composer = self.composer.read(cx);
        if composer.text().len() != 0 || !composer.focus_handle(cx).is_focused(window) {
            return false;
        }
        self.toggle_shown_option(OptionTarget::Digit(digit), cx)
    }

    fn toggle_shown_option(&mut self, target: OptionTarget<'_>, cx: &mut Context<Self>) -> bool {
        let Some(ActivityId::Question(rid)) = self.activity_dock.selected() else {
            return false;
        };
        if self.answers_in_flight.contains(rid) {
            return false;
        }
        let Some(request) = self.session.pending_user_input(rid) else {
            return false;
        };
        let Some(question) = request.questions.get(self.user_input.page(request)) else {
            return false;
        };
        // A retained mouse row names the choice the user saw; only the
        // current question declares whether it is still selectable and how.
        let option = match target {
            OptionTarget::Digit(digit) => {
                digit.checked_sub(1).and_then(|ix| question.options.get(ix))
            }
            OptionTarget::Row {
                request,
                question: qid,
                label,
            } if request == rid && qid == question.id => {
                question.options.iter().find(|option| option.label == label)
            }
            OptionTarget::Row { .. } => None,
        };
        let Some(option) = option else {
            return false;
        };
        self.user_input.toggle(
            &request.request_id,
            &question.id,
            &option.label,
            question.multi_select,
        );
        cx.notify();
        true
    }

    /// "Пропустить": the question goes unanswered.
    fn skip_question(&mut self, rid: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.user_input_request(rid) else {
            return;
        };
        let page = self.user_input.page(request);
        let count = request.questions.len();
        let Some(question) = request.questions.get(page) else {
            return;
        };
        let qid = question.id.clone();
        if page + 1 >= count {
            // Omit the last answer from the payload without erasing it on failure.
            self.submit_user_input(rid, AnswerAction::Skip(&qid), cx);
            self.focus(window, cx);
        } else {
            self.user_input.clear(rid, &qid, window, cx);
            self.advance(rid, page, count, cx);
        }
    }

    fn advance(&mut self, rid: &str, page: usize, count: usize, cx: &mut Context<Self>) {
        if page + 1 < count {
            self.user_input.set_page(rid, page + 1);
            cx.notify();
        } else {
            self.submit_user_input(rid, AnswerAction::Send, cx);
        }
    }
}
