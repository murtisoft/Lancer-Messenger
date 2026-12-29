//! The group chat methods of `Engine`: create, extend, rename, leave and send.

use super::*;

impl Engine {
    pub fn group_chats(&self) -> Vec<GroupChat> {
        self.inner.groups.lock().unwrap().list()
    }

    /// Create a group and tell the members. Members that are offline get the group when they
    /// next connect.
    pub async fn create_group_chat(&self, name: String, members: Vec<UserId>) -> Result<GroupChat> {
        let g = self.inner.groups.lock().unwrap().create(&self.inner.my_id, name, members)?;
        self.inner.group_hosts.lock().unwrap().insert(g.id, self.inner.my_id.clone());
        self.send_group_chat_info(&g).await;
        Ok(g)
    }

    /// The automatic name of the next group chat we create, e.g. `Amy's Group Chat 3`. The number is one more
    /// than the highest of today's group chat files hosted by us and of the group chats we host that are alive
    /// now, so it never repeats a number that is in the chat logs of the day.
    pub fn next_group_chat_name(&self) -> String {
        let host = self.inner.net.profile().shown_name().to_string();
        let mut highest = self.inner.history.as_ref().map_or(0, |h| h.max_group_number(&host, chrono::Local::now().date_naive()));
        let mine = hosted_by(&self.inner, &self.inner.my_id);
        for g in self.inner.groups.lock().unwrap().list().iter().filter(|g| mine.contains(&g.id)) {
            highest = highest.max(crate::file_names::group_number(&g.name).unwrap_or(0));
        }
        crate::group_chats::auto_name(&host, highest + 1)
    }

    pub async fn add_group_chat_members(&self, id: Uuid, new: Vec<UserId>) -> Result<GroupChat> {
        let g = self.inner.groups.lock().unwrap().add_members(&self.inner.my_id, &id, new)?;
        self.send_group_chat_info(&g).await;
        Ok(g)
    }

    pub async fn rename_group_chat(&self, id: Uuid, name: String) -> Result<GroupChat> {
        let g = self.inner.groups.lock().unwrap().rename(&self.inner.my_id, &id, name)?;
        self.send_group_chat_info(&g).await;
        Ok(g)
    }

    /// Leave a group chat on purpose (also ends our call in it). We are back only when someone invites us again.
    pub async fn leave_group_chat(&self, id: Uuid) -> Result<()> {
        if self.group_call_id() == Some(id) {
            self.leave_group_call().await;
        }
        let old = self.inner.groups.lock().unwrap().leave(&id)?.context("not in that group chat")?;
        for m in old.members.iter().filter(|m| **m != self.inner.my_id) {
            let _ = self.inner.net.send(m, Packet::GroupLeave { id }).await;
        }
        Ok(())
    }

    /// Send a message to every other member (one copy each, same message id). Group chat messages are
    /// live only: nothing is queued or saved, members that are offline right now are listed in
    /// `missed` and never get it.
    pub async fn send_group_chat_text(&self, group: Uuid, text: String) -> Result<GroupChatSent> {
        crate::protocol::check_text(&text)?;
        let g = self.inner.groups.lock().unwrap().get(&group).context("unknown group chat")?;
        let id = Uuid::new_v4();
        let me = self.inner.my_id.clone();
        let others: Vec<UserId> = g.members.into_iter().filter(|m| *m != me).collect();
        // Wait for the acks before sending: a fast one must not be lost. We wait for ourselves too, so
        // no end result can be reported before `Sent`.
        let waiting = others.iter().cloned().chain([me.clone()]);
        self.inner.group_chat_acks.lock().unwrap().insert(id, (group, GroupChatAcks::new(waiting)));
        let (mut missed, mut reached) = (Vec::new(), false);
        for m in others {
            let packet = Packet::Text { id, group: Some(group), text: text.clone() };
            if self.inner.net.send(&m, packet).await.is_err() {
                missed.push(m);
            } else {
                reached = true;
            }
        }
        let message = Message::new(id, ChatId::GroupChat(group), me.clone(), text);
        if !reached {
            self.inner.group_chat_acks.lock().unwrap().remove(&id);
            emit_status(&self.inner, ChatId::GroupChat(group), id, Delivery::Failed).await;
            return Ok(GroupChatSent { message, missed });
        }
        save_history(&self.inner, &message, true);
        emit_status(&self.inner, ChatId::GroupChat(group), id, Delivery::Sent).await;
        let done = {
            let mut acks = self.inner.group_chat_acks.lock().unwrap();
            let done = acks.get_mut(&id).and_then(|(_, a)| {
                for m in &missed {
                    a.drop_member(m);
                }
                a.ack(&me)
            });
            if done.is_some() {
                acks.remove(&id);
            }
            done
        };
        if let Some(state) = done {
            emit_status(&self.inner, ChatId::GroupChat(group), id, state).await;
        } else {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                sleep(ACK_TIMEOUT).await;
                let waiting = inner.group_chat_acks.lock().unwrap().contains_key(&id);
                if waiting {
                    emit_status(&inner, ChatId::GroupChat(group), id, Delivery::Unknown).await;
                }
            });
        }
        Ok(GroupChatSent { message, missed })
    }

    /// Nudge a chat (direct: that peer; group: every connected member). Live only, never queued.
    /// `Ok(false)`: inside the 5 s cooldown, nothing was sent. Error: nobody could be reached.
    pub async fn send_nudge(&self, chat: ChatId) -> Result<bool> {
        let (targets, group) = match &chat {
            ChatId::Direct(p) => (vec![p.clone()], None),
            ChatId::GroupChat(g) => {
                let grp = self.inner.groups.lock().unwrap().get(g).context("unknown group chat")?;
                (grp.members.into_iter().filter(|m| *m != self.inner.my_id).collect(), Some(*g))
            }
        };
        let ready = self.inner.nudge_out.lock().unwrap().entry(chat.clone()).or_default().ready_at(Instant::now());
        if !ready {
            return Ok(false);
        }
        let mut reached = 0;
        for m in &targets {
            if self.inner.net.send(m, Packet::Nudge { group }).await.is_ok() {
                reached += 1;
            }
        }
        anyhow::ensure!(reached > 0, "nobody is connected");
        self.inner.nudge_out.lock().unwrap().entry(chat).or_default().try_pass(Instant::now());
        Ok(true)
    }

    async fn send_group_chat_info(&self, g: &GroupChat) {
        for m in g.members.iter().filter(|m| **m != self.inner.my_id) {
            let _ = self.inner.net.send(m, group_chat_info(g)).await;
        }
    }

    pub async fn shutdown(&self) {
        for h in self.inner.tasks.lock().unwrap().drain(..) {
            h.abort();
        }
        self.inner.net.shutdown();
        let discovery = self.inner.discovery.lock().unwrap().take();
        if let Some(d) = discovery {
            d.shutdown().await;
        }
    }
}
