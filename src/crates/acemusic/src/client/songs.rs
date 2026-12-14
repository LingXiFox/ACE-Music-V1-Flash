//! Commands that make, list, inspect and steer songs.
use super::*;

impl Client<'_> {
    pub(super) fn lyrics(&self, fallback: Option<&str>, auto_stdin: bool) -> Result<String> {
        if let Some(path) = self.option("lyrics-file") {
            return read_text(path);
        }
        if let Some(value) = self.option("lyrics").or(fallback) {
            return Ok(value.into());
        }
        if auto_stdin && stdin_ready() {
            return read_text("-");
        }
        Ok(String::new())
    }

    pub(super) fn song_score(&self, key: &str) -> Result<Value> {
        self.say("Getting the song's score (SheetSage2 transcribes songs that have none)…");
        self.post(&format!("/api/sessions/{key}/score"), json!({}))
            .map_err(|e| {
                if e.to_string().contains("Install SheetSage2") {
                    anyhow::anyhow!(SHEETSAGE_GUIDE)
                } else {
                    e
                }
            })
    }

    pub(super) fn run(&self) -> Result<()> {
        let chosen = self
            .option("example")
            .map(|n| self.example(n))
            .transpose()?;
        let description = self
            .option("description")
            .filter(|s| !s.is_empty())
            .or_else(|| chosen.as_ref().and_then(|r| r["caption"].as_str()))
            .context("Give a description, or --example ID (see `acemusic examples`)")?;
        // Everything checkable here comes before ensure(), which may start the service
        // and prepare its Python environment: a mistyped option must not cost that.
        let lyrics = self.lyrics(chosen.as_ref().and_then(|r| r["lyrics"].as_str()), true)?;
        let duration = self.args.get_one::<f64>("duration").copied();
        // serde_json maps NaN/Infinity to null; reject them before that can change the request.
        if duration.is_some_and(|value| !value.is_finite()) {
            bail!("duration must be finite");
        }
        let score = self
            .option("score")
            .map(|path| fs::read_to_string(path).with_context(|| format!("Cannot read {path}")))
            .transpose()?;
        self.ensure()?;
        let mut request = json!({
            "caption": description,
            "lyrics": lyrics,
            "abc": self.flag("abc"),
            "music": true,
            "streaming": !self.flag("whole-song"),
            "concurrency": self.args.get_one::<u8>("concurrency").copied().unwrap_or(1),
        });
        if let Some(value) = self.args.get_one::<i64>("seed") {
            request["seed"] = json!(value);
        }
        if let Some(value) = duration {
            request["duration"] = json!(value);
        }
        if let Some(text) = score {
            request["score"] = json!(normalize_newlines(text));
        }
        if let Some(reference) = self.option("cover") {
            let source = if Path::new(reference).is_file() {
                id(&self.service.upload(reference)?)?.to_string()
            } else {
                self.song_id(reference)?
            };
            let score = self.song_score(&source)?;
            request["score"] = score["abc"].clone();
            if request.get("duration").is_none() {
                request["duration"] = json!(
                    (score["seconds"].as_f64().unwrap_or(0.0) * 100.0).round_ties_even() / 100.0
                );
            }
            if string(&request["lyrics"]).is_empty() {
                request["lyrics"] =
                    self.get(&format!("/api/sessions/{source}"))?["options"]["lyrics"].clone();
            }
        }
        if request["duration"]
            .as_f64()
            .is_some_and(|seconds| seconds > 600.0)
        {
            request["duration"] = json!(600.0);
        }
        if !string(&request["score"]).is_empty() {
            request["abc"] = json!(true);
        }
        let created = self.post("/api/sessions", request)?;
        let key = id(&created)?;
        if self.interactive() {
            terminal::song(&short(key), string(&created["song"]["title"]));
        } else {
            self.say(format!(
                "Song {}: {}",
                short(key),
                string(&created["song"]["title"])
            ));
        }
        self.finish(key, &self.follow(key, true)?)
    }

    pub(super) fn list(&self) -> Result<()> {
        self.ensure()?;
        let values = self.library(*self.args.get_one::<usize>("limit").unwrap_or(&20))?;
        let text = if values.is_empty() {
            "The library is empty.".into()
        } else {
            table(
                &["ID", "TITLE", "LENGTH", "STATUS", "MODIFIED"],
                values
                    .iter()
                    .map(|r| {
                        let time = chrono::DateTime::from_timestamp(
                            r["updated"].as_f64().unwrap_or(0.0) as i64,
                            0,
                        )
                        .map(|t| {
                            t.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M")
                                .to_string()
                        })
                        .unwrap_or_default();
                        vec![
                            short(string(&r["id"])),
                            truncate(string(&r["title"]), 40),
                            duration(&r["seconds"]),
                            string(&r["status"]).into(),
                            time,
                        ]
                    })
                    .collect(),
            )
        };
        self.emit(&json!(values), text)
    }

    pub(super) fn show(&self) -> Result<()> {
        self.ensure()?;
        let song = self.details(&self.song_id(self.required("song"))?)?;
        for field in ["score", "lyrics", "caption"] {
            if self.flag(field) {
                return self.emit(&json!({field:song[field]}), string(&song[field]));
            }
        }
        let mut text = format!(
            "Title      {}\nID         {}\nStatus     {}\nLength     {}",
            string(&song["title"]),
            string(&song["id"]),
            string(&song["status"]),
            duration(&song["seconds"])
        );
        if !song["uploaded"].is_null() && song["uploaded"] != false {
            text.push_str(&format!("\nUploaded   {}", song["uploaded"]));
        }
        if song["plan"].as_object().is_some_and(|m| !m.is_empty()) {
            let facts: Vec<_> = ["bpm", "keyscale", "timesignature", "duration"]
                .iter()
                .filter_map(|k| {
                    song["plan"].get(*k).map(|v| {
                        format!(
                            "{k} {}",
                            v.as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| v.to_string())
                        )
                    })
                })
                .collect();
            text.push_str(&format!("\nPlan       {}", facts.join(", ")));
        }
        let score = string(&song["score"]);
        text.push_str(&format!(
            "\nScore      {}\n\nDescription\n  {}\n\nLyrics\n  {}",
            if score.is_empty() {
                "none".into()
            } else {
                format!("yes, {} bar lines", score.matches('|').count())
            },
            if string(&song["caption"]).is_empty() {
                "(none)"
            } else {
                string(&song["caption"])
            },
            if string(&song["lyrics"]).is_empty() {
                "(none)".into()
            } else {
                string(&song["lyrics"]).replace('\n', "\n  ")
            }
        ));
        self.emit(&song, text)
    }

    pub(super) fn score(&self) -> Result<()> {
        let output = self.option("output");
        let kind = score::format(self.option("format"), output)?;
        if output == Some("-") && self.json {
            bail!("Use a score file with --json; stdout cannot contain both score data and JSON");
        }
        self.ensure()?;
        let key = self.song_id(self.required("song"))?;
        let mut result = self.song_score(&key)?;
        // Keep the existing plain ABC stdout contract; converted formats default
        // to a file so a MIDI payload cannot accidentally be printed on a terminal.
        if output.is_none() && kind == "abc" {
            return self.emit(&result, string(&result["abc"]));
        }
        let bytes = score::encode(string(&result["abc"]), &kind)?;
        if output == Some("-") {
            let mut stdout = io::stdout().lock();
            stdout.write_all(&bytes)?;
            stdout.flush()?;
            return Ok(());
        }
        let default = format!("{}.{}", short(&key), score::extension(&kind));
        let path = score::save(Path::new(output.unwrap_or(&default)), &bytes)?;
        result["file"] = json!(path);
        result["format"] = json!(kind);
        self.emit(&result, path)
    }

    pub(super) fn current(&self, statuses: &[&str]) -> Result<String> {
        let info = self.get("/api/info")?;
        if statuses.contains(&"running")
            && let Some(key) = info["current"].as_str().filter(|s| !s.is_empty())
        {
            return Ok(key.into());
        }
        self.library(40)?
            .iter()
            .find(|r| statuses.contains(&string(&r["status"])))
            .and_then(|r| r["id"].as_str())
            .map(str::to_string)
            .with_context(|| format!("No song is {}; name one", statuses.join(" or ")))
    }

    pub(super) fn control(&self, action: &str) -> Result<()> {
        if action == "resume" {
            self.ensure()?;
        } else if self.service.reachable()?.is_none() {
            // Pausing or stopping cannot create work or load models. Only a
            // resume needs the startup/readiness path used by generation.
            bail!(
                "No ACE Music service answers at {}; no song was changed.",
                self.service.host
            );
        }
        let statuses: &[&str] = match action {
            "resume" => &["paused"],
            "stop" => &["running", "queued", "pausing", "paused"],
            _ => &["running", "queued", "pausing"],
        };
        let key = if let Some(value) = self.option("song") {
            self.song_id(value)?
        } else {
            self.current(statuses)?
        };
        let reply = self.post(&format!("/api/sessions/{key}/{action}"), json!({}))?;
        if action == "resume" {
            return self.finish(&key, &self.follow(&key, false)?);
        }
        let mut status = string(&reply["status"]).to_string();
        for _ in 0..240 {
            if !["running", "queued", "pausing"].contains(&status.as_str()) {
                break;
            }
            if interrupted() {
                bail!(Interrupted);
            }
            thread::sleep(Duration::from_millis(500));
            status = string(&self.get(&format!("/api/sessions/{key}"))?["status"]).into();
        }
        self.emit(
            &json!({"id":key,"status":status}),
            format!("Song {}: {status}", short(&key)),
        )
    }

    pub(super) fn retake(&self) -> Result<()> {
        let at = self.args.get_one::<f64>("at").context("Missing --at")?;
        if !at.is_finite() {
            bail!("retake cut must be finite");
        }
        let seed = self
            .args
            .get_one::<i64>("seed")
            .copied()
            .unwrap_or_else(|| (rand::random::<u32>() % (i32::MAX as u32)) as i64);
        let mut request = json!({"seconds":at,"seed":seed});
        for (flag, key) in [("duration", "duration"), ("max-duration", "max_duration")] {
            if let Some(value) = self.args.get_one::<f64>(flag).copied() {
                if !value.is_finite() || value < 0.08 {
                    bail!("{flag} must be finite and at least 0.08");
                }
                request[key] = json!(value.min(600.0));
            }
        }
        self.ensure()?;
        let source = self.song_id(self.required("song"))?;
        let reply = self.post(&format!("/api/sessions/{source}/retake"), request)?;
        let key = id(&reply)?;
        self.say(format!(
            "Song {}: {} kept up to {at} s, the rest written again",
            short(key),
            short(&source)
        ));
        self.finish(key, &self.follow(key, false)?)
    }

    pub(super) fn edit(&self) -> Result<()> {
        self.ensure()?;
        let key = self.song_id(self.required("song"))?;
        let mut changes = json!({});
        if let Some(value) = self.option("title") {
            changes["title"] = json!(value);
        }
        if let Some(value) = self.option("description") {
            changes["caption"] = json!(value);
        }
        if self.option("lyrics-file").is_some() || self.option("lyrics").is_some() {
            changes["lyrics"] = json!(self.lyrics(None, false)?);
        }
        if changes.as_object().is_none_or(|m| m.is_empty()) {
            bail!("Nothing to change: give --title, --description, --lyrics or --lyrics-file");
        }
        self.post(&format!("/api/sessions/{key}/song"), changes)?;
        self.emit(
            &self.details(&key)?,
            format!("Song {} updated", short(&key)),
        )
    }
}
