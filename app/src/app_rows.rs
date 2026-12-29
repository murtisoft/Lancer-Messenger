//! What the UI shows for the model: sidebar rows and message rows.

use super::*;

/// The picture of a file preview (WebP bytes from the engine) for the UI; `None` when it does not decode.
fn preview_image(webp: &[u8]) -> Option<slint::Image> {
    let picture = image::load_from_memory_with_format(webp, image::ImageFormat::WebP).ok()?;
    Some(emoji::to_slint(&picture.to_rgba8()))
}

/// `ChatMessage.delivery` code of one tick: 0 not drawn, 1 grey tick, 2 red cross, 3 yellow question mark,
/// 4 hourglass (waiting for the peer; only `set_ticks` gives it).
fn tick_code(t: Tick) -> i32 {
    match t {
        Tick::Pending => 0,
        Tick::Ok => 1,
        Tick::Cross => 2,
        Tick::Question => 3,
    }
}

fn set_ticks(msg: &mut ChatMessage, t: Ticks) {
    // A first tick that is a question mark means nothing left this computer yet (queued for an offline
    // peer, `Delivery::Unknown` before `Sent`): that is waiting, not doubt.
    msg.delivery = if t.sent == Tick::Question { 4 } else { tick_code(t.sent) };
    msg.delivery2 = tick_code(t.delivered);
}

/// How many view rows a layout row takes (a message with rule lines takes several).
fn row_span(lines: &[Line], row: &Row) -> usize {
    match row {
        Row::Message { index, .. } => split_rules(&lines[*index].text).len(),
        _ => 1,
    }
}

impl App {
    /// The language changed: build again what Rust wrote into the UI. Notes already in a chat stay as written.
    pub(crate) fn retranslate(&mut self) {
        self.rebuild();
        if let Some(lines) = self.selected.as_ref().and_then(|chat| self.chats.get(chat)) {
            self.log.replace(self.rows_for(lines, 0));
        }
        self.refresh_typing();
        self.refresh_call_here();
        self.refresh_ongoing();
        self.refresh_group_chat_bar();
    }

    /// Live avatar bytes if the peer has any, else the copy in `Avatars/` (empty image if neither).
    pub(crate) fn avatar_of(&self, id: &UserId, live: Option<&[u8]>) -> slint::Image {
        self.avatars.get(id, live, || {
            let dir = lancer_core::dirs::DataDirs::new(&self.dir).avatars();
            lancer_core::avatar_cache::load_cached_avatar(&dir, id)
        })
    }

    pub(crate) fn to_row(&self, e: &Entry) -> ListEntry {
        match e {
            Entry::Header { key, title, count, collapsed } => ListEntry {
                is_header: true,
                key: key.as_str().into(),
                header: title.as_str().into(),
                collapsed: *collapsed,
                count: *count as i32,
                row: Default::default(),
            },
            Entry::Peer(p) => ListEntry {
                row: ChatRow {
                    name: p.shown_name().into(),
                    initial: initial_for(p.shown_name()).into(),
                    tint: tint_for(&p.id.0),
                    avatar: self.avatar_of(&p.id, p.avatar.as_deref()),
                    detail: status_text(p.status).into(),
                    status: ui_status(p.status),
                    is_group_chat: false,
                    unread: self.unread.get(&ChatId::Direct(p.id.clone())).copied().unwrap_or(0),
                },
                ..Default::default()
            },
            Entry::GroupChat(g) => ListEntry {
                row: ChatRow {
                    name: g.name.as_str().into(),
                    initial: initial_for(&g.name).into(),
                    tint: tint_for(&g.id.to_string()),
                    avatar: Default::default(),
                    detail: group_chat_detail(g, &self.me.id, |id| fallback_name(self.known.get(id), &id.0)).into(),
                    status: UserStatus::Online,
                    is_group_chat: true,
                    unread: self.unread.get(&ChatId::GroupChat(g.id)).copied().unwrap_or(0),
                },
                ..Default::default()
            },
        }
    }

    pub(crate) fn bubble(&self, l: &Line) -> ChatMessage {
        if l.system {
            return ChatMessage { text: l.text.as_str().into(), time: l.time.as_str().into(), is_system: true, ..Default::default() };
        }
        let profile = if l.from == self.me.id { Some(&self.me) } else { self.known.get(&l.from) };
        let name = match (profile, &l.name) {
            (None, Some(saved)) => saved.clone(),
            _ => fallback_name(profile, &l.from.0),
        };
        let mut msg = ChatMessage {
            initial: initial_for(&name).into(),
            tint: tint_for(&l.from.0),
            avatar: self.avatar_of(&l.from, profile.and_then(|p| p.avatar.as_deref())),
            sender: name.into(),
            text: l.text.as_str().into(),
            time: l.time.as_str().into(),
            outgoing: l.outgoing,
            ..Default::default()
        };
        if l.file.is_none() {
            let targets: Vec<slint::SharedString> = links::parse(&l.text)
                .into_iter()
                .filter_map(|p| match p {
                    links::Piece::Link { target, .. } => Some(target.into()),
                    links::Piece::Text(_) => None,
                })
                .collect();
            msg.link_targets = slint::ModelRc::new(slint::VecModel::from(targets));
        }
        if let Some(g) = l.file.and_then(|id| self.group_sends.get(&id)) {
            let s = g.summary(&self.transfers);
            msg.is_file = true;
            msg.file_name = g.name.as_str().into();
            msg.file_size = format_size(g.size).into();
            msg.file_percent = if s.finished { -1 } else { s.percent as i32 };
            msg.file_status = s.text.as_str().into();
            msg.file_failed = s.finished && s.peers.iter().any(|p| matches!(p.state, State::Failed | State::Rejected));
            let lines: Vec<String> = s.peers.iter().map(|p| format!("{}: {}", self.display_name(&p.peer), p.text)).collect();
            msg.file_details = lines.join("\n").into();
            // Cancel on a group chat card stops the whole share (every waiting or running transfer)
            msg.file_cancel = !s.finished && l.file.is_some_and(|b| self.group_shares.contains_key(&b));
            msg.file_id = l.file.map(|b| b.to_string()).unwrap_or_default().into();
            msg.file_done = l.outgoing && s.finished; // Open / Show in folder: our own source file
            if l.outgoing {
                set_ticks(&mut msg, offer_ticks(s.peers.iter().map(|p| (p.state, p.offer_acked))));
            }
            if let Some(picture) = g.preview(&self.transfers).as_deref().and_then(preview_image) {
                msg.file_preview = picture;
            }
        } else if let Some(t) = l.file.and_then(|id| self.transfers.find(id)) {
            msg.is_file = true;
            msg.file_name = t.name.as_str().into();
            msg.file_size = format_size(t.size).into();
            msg.file_percent = if t.state == State::Active { t.percent() as i32 } else { -1 };
            msg.file_status = t.status_text().into();
            msg.file_failed = matches!(t.state, State::Failed | State::Rejected);
            msg.file_offer = t.incoming && t.state == State::Offered;
            msg.file_cancel = t.state == State::Active || (!t.incoming && t.state == State::Offered);
            msg.file_id = t.id.to_string().into();
            msg.file_done = t.state == State::Done && t.path.is_some();
            if !t.incoming {
                set_ticks(&mut msg, offer_ticks([(t.state, t.offer_acked)]));
            }
            if let Some(picture) = t.preview.as_deref().and_then(preview_image) {
                msg.file_preview = picture;
            }
        } else if let Some((name, error)) = l.file.and_then(|id| self.preparing.get(&id)) {
            msg.is_file = true;
            msg.file_name = name.as_str().into();
            msg.file_percent = -1;
            msg.file_status = error.as_ref().map_or_else(|| crate::i18n::tr("Preparing..."), |e| crate::i18n::tr_args("Failed: {}", &[&e.to_string()])).into();
            msg.file_failed = error.is_some();
            msg.file_id = l.file.map(|b| b.to_string()).unwrap_or_default().into();
        }
        if l.outgoing && l.file.is_none() {
            set_ticks(&mut msg, self.status.get(&l.id).copied().unwrap_or_default());
        }
        msg
    }

    /// The chat view rows for `lines[skip..]`, given the lines before them: day rules and
    /// stacked messages come from `layout_rows`, rule lines (`--`) split a message into rows.
    pub(crate) fn rows_for(&self, lines: &[Line], skip: usize) -> Vec<ChatMessage> {
        let slots: Vec<_> = lines.iter().map(Line::slot).collect();
        let done = layout_rows(&slots[..skip]).len();
        layout_rows(&slots).into_iter().skip(done).flat_map(|r| self.row_messages(lines, r)).collect()
    }

    /// The view rows of one layout row (a message with rule lines becomes several).
    pub(crate) fn row_messages(&self, lines: &[Line], row: Row) -> Vec<ChatMessage> {
        match row {
            Row::DayRule(day) => vec![ChatMessage { text: day_label(day).into(), is_day: true, ..Default::default() }],
            Row::System { index } => vec![self.bubble(&lines[index])],
            Row::Message { index, header } => {
                let line = &lines[index];
                let base = self.bubble(line);
                split_rules(&line.text)
                    .into_iter()
                    .enumerate()
                    .map(|(k, part)| {
                        let mut m = base.clone();
                        m.stacked = !header || k > 0;
                        if k > 0 {
                            m.delivery = 0; // ticks only on a message's first row
                            m.delivery2 = 0;
                        }
                        match part {
                            Part::Text(s) => m.text = s.into(),
                            Part::Rule => {
                                m.is_rule = true;
                                m.text = "".into();
                            }
                        }
                        m
                    })
                    .collect()
            }
        }
    }

    /// Delivery state of a sent message changed: remember it and redraw the row if visible.
    pub(crate) fn set_status(&mut self, chat: ChatId, id: uuid::Uuid, state: Delivery) {
        // `Ticks::apply` keeps a delivered message delivered, also when the ack overtook the engine's own
        // `Sent` / `Unknown` report (fast network), and lets late acks turn crosses and question marks grey.
        let ticks = self.status.get(&id).copied().unwrap_or_default().apply(state);
        self.status.insert(id, ticks);
        // the saved line shows the ticks too (20.2.3)
        let day = self.chats.get(&chat).and_then(|ls| ls.iter().find(|l| l.id == id && l.outgoing && l.file.is_none())).map(|l| l.day);
        if let Some(day) = day {
            self.engine.save_ticks(&chat, day, id, ticks);
        }
        self.refresh_line(&chat, |l| l.id == id && l.file.is_none());
    }

    /// Redraw the first view row of the first line matching `pred`, if that chat is open.
    pub(crate) fn refresh_line(&self, chat: &ChatId, pred: impl Fn(&Line) -> bool) {
        if self.selected.as_ref() != Some(chat) {
            return;
        }
        let Some(lines) = self.chats.get(chat) else { return };
        if let Some(i) = lines.iter().position(|l| pred(l)) {
            let slots: Vec<_> = lines.iter().map(Line::slot).collect();
            let rows = layout_rows(&slots);
            if let Some(pos) = rows.iter().position(|r| matches!(r, Row::Message { index, .. } if *index == i)) {
                // earlier messages may span several view rows
                let first: usize = rows[..pos].iter().map(|r| row_span(lines, r)).sum();
                if let Some(card) = self.row_messages(lines, rows[pos].clone()).into_iter().next() {
                    self.log.set(first, card);
                }
            }
        }
    }
}
