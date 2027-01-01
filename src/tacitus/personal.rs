//! Ciò che resta tra i propri dispositivi: le note a sé stessi e l'ordine delle chat.

use anyhow::Result;
use serde_json::{Value, json};

use super::{Line, keep, kept, now, now_ms, text};
use crate::actions::Action;
use crate::store::{self, role};

/// La chat con sé stessi. Il server non ne sa niente.
pub const NOTES: &str = "salvati";

impl Line {
    /// La chat delle note c'è da subito. Se viene eliminata non ricompare da sola.
    pub(super) fn open_notes(&self) {
        let known = kept(&self.hub.store, &self.account, "notes").is_ok_and(|k| !k.is_empty());
        if !known {
            self.save(|c| {
                store::put_chat(c, &self.account, NOTES, Some(t!("Messaggi salvati", "Saved messages")), now(), None)?;
                store::put_role(c, &self.account, NOTES, role::TACITUS_NOTES, "")?;
                keep(c, &self.account, "notes", "", "")
            });
        }
    }

    /// Una scelta sulle chat fatta qui, da ripetere sugli altri dispositivi.
    pub(super) fn share_habit(&self, action: &Action) {
        // Finché non si conosce il loro elenco, mandare il proprio lo cancellerebbe.
        if !self.state().devices.knows_habits() {
            return;
        }
        let op = match action {
            Action::PinChat { chat, .. } if chat != NOTES => json!({"kind": "chat.fissate", "ordine": self.chosen("pinned>0 ORDER BY pin_order")}),
            Action::Archive { chat, .. } if chat != NOTES => json!({"kind": "chat.archiviate", "chiavi": self.chosen("archived>0 ORDER BY ts DESC")}),
            Action::Mute { chat, .. } => {
                let Some(row) = self.hub.store.chat(&self.account, chat).filter(|c| c.role == role::TACITUS_GROUP) else { return };
                let mut op = json!({"kind": "gruppo.mute", "groupId": chat});
                match row.muted_until {
                    0 => {}
                    -1 => op["silenziatoFinoA"] = json!("sempre"),
                    until => op["silenziatoFinoA"] = json!(until),
                }
                return self.share(op, None);
            }
            _ => return,
        };
        let (mut op, at) = (op, now_ms());
        op["aggiornatoIl"] = json!(at);
        self.save(|c| keep(c, &self.account, "habit", op["kind"].as_str().unwrap_or_default(), &at.to_string()));
        self.share(op, None);
    }

    /// Le chat che rispondono alla domanda, scritte come le scrive Tacitus.
    fn chosen(&self, which: &str) -> Vec<String> {
        let all = format!("SELECT id, role FROM chats WHERE account=?1 AND role IN ({}, {}) AND {which}", role::PLAIN, role::TACITUS_GROUP);
        let named = |r: &rusqlite::Row<'_>| Ok(format!("{}:{}", if r.get::<_, i64>(1)? == role::TACITUS_GROUP { "gruppo" } else { "contatto" }, r.get::<_, String>(0)?));
        self.hub.store.read(&all, [&self.account], named).unwrap_or_default()
    }

    /// Una scelta fatta altrove. Vale solo se è più recente di quella che c'è.
    pub(super) fn habit_told(&self, kind: &str, about: &Value) -> Result<()> {
        let (store, account) = (&self.hub.store, self.account.as_str());
        if kind == "gruppo.mute" {
            let until = match &about["silenziatoFinoA"] {
                Value::String(_) => -1,
                until => until.as_i64().unwrap_or(0),
            };
            return store.set_muted(account, &text(&about["groupId"]), until);
        }
        let at = about["aggiornatoIl"].as_u64().unwrap_or(0);
        let last = kept(store, account, "habit")?.into_iter().find(|(id, _)| id == kind).and_then(|(_, at)| at.parse().ok()).unwrap_or(0);
        if at <= last {
            return Ok(());
        }
        let (pins, list, column) = (kind == "chat.fissate", if kind == "chat.fissate" { "ordine" } else { "chiavi" }, if kind == "chat.fissate" { "pinned" } else { "archived" });
        let wanted: Vec<String> = about[list].as_array().into_iter().flatten().filter_map(|key| key.as_str()?.split_once(':').map(|(_, id)| id.to_string())).collect();
        let before = store.read(&format!("SELECT id FROM chats WHERE account=?1 AND id<>?2 AND {column}>0"), [account, NOTES], |r| r.get::<_, String>(0))?;
        let put = |chat: &str, on: bool| if pins { store.set_pinned(account, chat, on) } else { store.set_archived(account, chat, on) };
        before.iter().filter(|chat| !wanted.contains(chat)).try_for_each(|chat| put(chat, false))?;
        wanted.iter().try_for_each(|chat| put(chat, true))?;
        if pins {
            store.order_pins(&wanted.into_iter().map(|chat| (account.to_string(), chat)).collect::<Vec<_>>())?;
        }
        store.batch(|c| keep(c, account, "habit", kind, &at.to_string()))
    }

    /// Le note che un altro dispositivo aveva già.
    pub(super) fn notes_told(&self, about: &Value) -> Result<()> {
        self.open_notes();
        for said in about["messaggi"].as_array().into_iter().flatten() {
            self.recall(NOTES, false, said, None, false)?;
        }
        self.pins_told(NOTES, &about["messaggiFissati"])
    }
}
