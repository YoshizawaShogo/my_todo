//! 画面の線表・「要確認」・「今日すること」と同じ判定を、サーバー側でも出す（MCP 用）。
//! 画面（app.js・gantt.js・alerts.js）の判定を写したもの。片方を変えたらもう片方も合わせる。
//! 日付はすべて YYYY-MM-DD の文字列のまま比べる（辞書順 = 日付順）。

use std::collections::HashMap;

use jiff::ToSpan;
use rusqlite::Connection;
use serde::Serialize;

use super::work_service::{self, Settings};
use super::{ServiceResult, calendar, task_service};
use crate::model::{Task, TaskKind, TaskStatus};

/// タスクの木を引くための索引
pub struct Tree<'a> {
    pub by_id: HashMap<i64, &'a Task>,
    children: HashMap<i64, Vec<&'a Task>>,
}

/// 期間（始まり・終わり）。どちらかがないこともある
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Span {
    pub start: Option<String>,
    pub end: Option<String>,
}

/// 負荷：見積もり（分）と期間の平日の数
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Load {
    pub estimate_min: i64,
    pub weekdays: i64,
    pub start: String,
    pub end: String,
}

/// 進捗（0〜100）。computed は子の進捗から計算したか
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Progress {
    pub percent: i64,
    pub computed: bool,
}

/// イナズマ線で見た、予定に対する進み具合
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pace {
    /// 遅れ
    Behind,
    /// 予定どおり
    OnTrack,
    /// 進み
    Ahead,
}

/// 1 件のタスクの知らせ（期限切れなど）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct TaskAlerts {
    /// 終了予定日を過ぎても完了していない
    pub overdue: bool,
    /// 開始予定日を過ぎても未着手
    pub late_start: bool,
    /// 次にやる日を過ぎている
    pub next_overdue: bool,
}

/// 詰め込みすぎの期間：まるごと収まるタスクの残りの見積もりの合計が、平日 × 1D を超える
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Overload {
    pub start: String,
    pub end: String,
    /// 残りの見積もりの合計（分）
    pub total_min: i64,
    /// 期間の平日 × 1D（分）
    pub capacity_min: i64,
    pub task_ids: Vec<i64>,
}

/// 依存関係（pre を終えてから post を始める）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Dependency {
    pub pre_id: i64,
    pub post_id: i64,
    /// 順番が逆（pre が終わる予定より前に post を始める予定）
    pub broken: bool,
}

/// 順番が逆か（pre が終わる予定より前に post を始める予定）。どちらかが完了していれば問題にしない。
/// 日付は依存関係で使う日付（dep_dates）。自分と他の人のタスクのように、別の木のタスクどうしでも使う
fn order_broken(pre: &Task, a: &Span, post: &Task, b: &Span) -> bool {
    if pre.status == TaskStatus::Done || post.status == TaskStatus::Done {
        return false;
    }
    matches!((&a.end, &b.start), (Some(e), Some(s)) if s < e)
}

/// 他の人のタスクとの依存関係（自分のメモ）が、いまどうなっているか
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerLinkState {
    /// 相手のタスクが見つかった
    Ok,
    /// 相手のファイルは読めたが、そのタスクがない（消した・番号が別のタスクに使われた）
    Missing,
    /// 相手のファイルをまだ読めていない・読めない
    Unreadable,
    /// 相手を「表示する人」から外した
    NotListed,
}

/// 相手のファイルを読んだ結果（関係の状態を決めるために渡す）
pub enum PeerSource<'a> {
    NotListed,
    Unreadable,
    Loaded {
        tasks: &'a [Task],
        info: &'a [TaskInfo],
    },
}

/// 画面に渡す、他の人のタスクとの依存関係
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PeerLinkView {
    #[serde(flatten)]
    pub link: PeerLinkRow,
    pub state: PeerLinkState,
    /// 相手のタスクの名前（見つかればいまの名前、なければ足したときの控え）
    pub peer_title: String,
    /// 順番が逆（見つかったときだけ判定する）
    pub broken: bool,
}

/// 画面に渡す関係の中身（控えの名前と作った日時は peer_title・状態にまとめるので渡さない）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PeerLinkRow {
    pub own_id: i64,
    pub peer_path: String,
    pub peer_task_id: i64,
    pub own_side: crate::model::OwnSide,
}

/// 自分のタスクと他の人のタスクの関係それぞれについて、相手のタスクが見つかるか・順番が逆かを決める。
/// 相手のタスクは番号と作った日時の両方が合うものだけを同じタスクとみなす
pub fn peer_link_views<'a>(
    own_tasks: &[Task],
    links: Vec<super::peer_link_service::PeerLink>,
    peer_of: impl Fn(&str) -> PeerSource<'a>,
) -> Vec<PeerLinkView> {
    use crate::model::OwnSide;
    let tree = Tree::new(own_tasks);
    links
        .into_iter()
        .filter_map(|l| {
            let own = tree.by_id.get(&l.own_id).copied()?;
            let row = PeerLinkRow {
                own_id: l.own_id,
                peer_path: l.peer_path.clone(),
                peer_task_id: l.peer_task_id,
                own_side: l.own_side,
            };
            let (state, title, broken) = match peer_of(&l.peer_path) {
                PeerSource::NotListed => (PeerLinkState::NotListed, l.peer_title, false),
                PeerSource::Unreadable => (PeerLinkState::Unreadable, l.peer_title, false),
                PeerSource::Loaded { tasks, info } => {
                    let hit = tasks
                        .iter()
                        .position(|t| t.id == l.peer_task_id && t.created_at == l.peer_created_at);
                    match hit {
                        None => (PeerLinkState::Missing, l.peer_title, false),
                        Some(i) => {
                            let peer = &tasks[i];
                            let peer_dates = info
                                .iter()
                                .find(|x| x.id == peer.id)
                                .map(|x| x.dep_dates.clone())
                                .unwrap_or_default();
                            let own_dates = tree.dep_dates(own);
                            let broken = match l.own_side {
                                OwnSide::Pre => order_broken(own, &own_dates, peer, &peer_dates),
                                OwnSide::Post => order_broken(peer, &peer_dates, own, &own_dates),
                            };
                            (PeerLinkState::Ok, peer.title.clone(), broken)
                        }
                    }
                }
            };
            Some(PeerLinkView {
                link: row,
                state,
                peer_title: title,
                broken,
            })
        })
        .collect()
}

/// 画面の「要確認」と同じまとまり（タスクの id）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alerts {
    pub overdue: Vec<i64>,
    pub late_start: Vec<i64>,
    pub next_overdue: Vec<i64>,
    pub broken_dependencies: Vec<Dependency>,
    pub no_estimate: Vec<i64>,
    /// 1 件だけで期間に収まらない（見積もり > 期間の平日 × 1D）
    pub too_heavy: Vec<i64>,
    pub overloaded_periods: Vec<Overload>,
}

/// 画面の「今日すること」と同じまとまり（タスクの id）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TodayList {
    pub date: String,
    /// 今日が終了予定日
    pub end: Vec<i64>,
    /// 今日が次にやる日
    pub next_action: Vec<i64>,
    /// 今日が開始予定日
    pub start: Vec<i64>,
    /// 期間の途中（子のないタスクだけ）
    pub during: Vec<i64>,
}

fn add_days(d: &str, n: i64) -> Option<String> {
    let date = super::parse_date(d).ok()?;
    date.checked_add(n.days()).ok().map(|x| x.to_string())
}

/// start〜end の日付（両端を含む）。10 年を超えるときは打ち切る
fn days_in(start: &str, end: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut d = start.to_string();
    while d.as_str() <= end && out.len() <= 3660 {
        let next = add_days(&d, 1);
        out.push(d);
        match next {
            Some(n) => d = n,
            None => break,
        }
    }
    out
}

fn is_weekday(d: &str) -> bool {
    super::parse_date(d).is_ok_and(calendar::is_weekday)
}

/// 期間の平日（平日がなければ全部の日）
pub fn work_days(start: &str, end: &str) -> Vec<String> {
    let all = days_in(start, end);
    let weekdays: Vec<String> = all.iter().filter(|d| is_weekday(d)).cloned().collect();
    if weekdays.is_empty() { all } else { weekdays }
}

/// 期間の平日の数（平日がなければ日数）
pub fn weekdays_in(start: &str, end: &str) -> i64 {
    work_days(start, end).len() as i64
}

impl<'a> Tree<'a> {
    pub fn new(tasks: &'a [Task]) -> Self {
        let mut children: HashMap<i64, Vec<&Task>> = HashMap::new();
        for t in tasks {
            if let Some(p) = t.parent_id {
                children.entry(p).or_default().push(t);
            }
        }
        for list in children.values_mut() {
            list.sort_by_key(|t| (t.sort_order, t.id));
        }
        Tree {
            by_id: tasks.iter().map(|t| (t.id, t)).collect(),
            children,
        }
    }

    pub fn children(&self, id: i64) -> &[&'a Task] {
        self.children.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// バーにする期間：予定を優先し、なければ実績（着手日・完了日）で補う
    /// バーにする期間：予定。予定がなければ、完了したタスクだけ実績（着手〜完了）。
    /// 作業中・未着手で予定のないタスクには、着手日からバーを作らない（予定を決めていないのにバーが出ると紛らわしいため。次の予定 ▶ だけ出る）
    pub fn span_of(t: &Task) -> Span {
        let start = t.planned_start.clone().or_else(|| match t.status {
            TaskStatus::Done => t.started_at.as_ref().map(|s| s.chars().take(10).collect()),
            TaskStatus::Todo | TaskStatus::Doing => None,
        });
        let end = t.planned_end.clone().or_else(|| match t.status {
            TaskStatus::Done => t
                .completed_at
                .as_ref()
                .map(|s| s.chars().take(10).collect()),
            TaskStatus::Todo | TaskStatus::Doing => None,
        });
        Span { start, end }
    }

    /// 子孫の期間をまとめた範囲（親の「子の範囲」）
    pub fn subtree_span(&self, t: &Task) -> Option<Span> {
        let mut lo: Option<String> = None;
        let mut hi: Option<String> = None;
        let mut stack: Vec<&Task> = self.children(t.id).to_vec();
        while let Some(x) = stack.pop() {
            let s = Self::span_of(x);
            let next = match x.status {
                TaskStatus::Done => None,
                TaskStatus::Todo | TaskStatus::Doing => x.next_action_date.clone(),
            };
            for d in [s.start, s.end, next].into_iter().flatten() {
                if lo.as_ref().is_none_or(|l| d < *l) {
                    lo = Some(d.clone());
                }
                if hi.as_ref().is_none_or(|h| d > *h) {
                    hi = Some(d);
                }
            }
            stack.extend(self.children(x.id));
        }
        lo.map(|l| Span {
            start: Some(l),
            end: hi,
        })
    }

    /// 依存関係で使う日付：始まり（なければ終わり）と終わり（なければ始まり）。日付のない親は子の範囲
    pub fn dep_dates(&self, t: &Task) -> Span {
        let mut s = Self::span_of(t);
        if s.start.is_none()
            && s.end.is_none()
            && let Some(sub) = self.subtree_span(t)
        {
            s = sub;
        }
        Span {
            start: s.start.clone().or_else(|| s.end.clone()),
            end: s.end.or(s.start),
        }
    }

    /// 順番が逆か。どちらかが完了していれば問題にしない
    pub fn dependency_broken(&self, pre: &Task, post: &Task) -> bool {
        order_broken(pre, &self.dep_dates(pre), post, &self.dep_dates(post))
    }

    /// すべての依存関係
    pub fn dependencies(&self, tasks: &[Task]) -> Vec<Dependency> {
        let mut out = Vec::new();
        for post in tasks {
            for pre_id in &post.depends_on {
                if let Some(pre) = self.by_id.get(pre_id) {
                    out.push(Dependency {
                        pre_id: *pre_id,
                        post_id: post.id,
                        broken: self.dependency_broken(pre, post),
                    });
                }
            }
        }
        out
    }

    /// 見積もり（分）：自分の見積もり、なければ子の見積もりの合計
    pub fn estimate(&self, t: &Task) -> Option<i64> {
        if let Some(e) = t.estimate_min.filter(|e| *e > 0) {
            return Some(e);
        }
        let ests: Vec<i64> = self
            .children(t.id)
            .iter()
            .filter_map(|c| self.estimate(c))
            .collect();
        if ests.is_empty() {
            None
        } else {
            Some(ests.iter().sum())
        }
    }

    /// 子孫のどれかに自分の見積もりがあるか
    fn has_descendant_estimate(&self, t: &Task) -> bool {
        self.children(t.id)
            .iter()
            .any(|c| c.estimate_min.is_some_and(|e| e > 0) || self.has_descendant_estimate(c))
    }

    /// 子孫も含めた実績（分）
    pub fn subtree_actual(&self, t: &Task) -> i64 {
        t.actual_min
            + self
                .children(t.id)
                .iter()
                .map(|c| self.subtree_actual(c))
                .sum::<i64>()
    }

    pub fn load(&self, t: &Task) -> Option<Load> {
        let estimate_min = self.estimate(t)?;
        let s = Self::span_of(t);
        let start = s.start.clone().or_else(|| s.end.clone())?;
        let end = s.end.or(s.start)?;
        if start > end {
            return None;
        }
        Some(Load {
            estimate_min,
            weekdays: weekdays_in(&start, &end),
            start,
            end,
        })
    }

    /// 1 件だけで期間に収まらない
    pub fn too_heavy(&self, t: &Task, day_min: i64) -> bool {
        t.status != TaskStatus::Done
            && self
                .load(t)
                .is_some_and(|l| l.estimate_min > l.weekdays * day_min)
    }

    pub fn needs_estimate(&self, t: &Task) -> bool {
        match (t.status, t.kind) {
            (TaskStatus::Done, _) | (_, TaskKind::External) => false,
            (TaskStatus::Todo | TaskStatus::Doing, TaskKind::Own) => self.estimate(t).is_none(),
        }
    }

    /// 進捗。完了は 100。子があれば子の進捗を見積もりで重み付けした平均（見積もりのない子があれば均等）
    pub fn progress(&self, t: &Task) -> Progress {
        if t.status == TaskStatus::Done {
            return Progress {
                percent: 100,
                computed: false,
            };
        }
        let kids = self.children(t.id);
        if kids.is_empty() {
            let percent = match t.status {
                TaskStatus::Todo => 0,
                TaskStatus::Doing | TaskStatus::Done => t.progress.unwrap_or(0),
            };
            return Progress {
                percent,
                computed: false,
            };
        }
        let ests: Vec<Option<i64>> = kids.iter().map(|c| self.estimate(c)).collect();
        let weighted = ests.iter().all(Option::is_some);
        let (mut sum, mut total) = (0.0, 0.0);
        for (c, e) in kids.iter().zip(&ests) {
            let w = if weighted { e.unwrap_or(1) as f64 } else { 1.0 };
            sum += self.progress(c).percent as f64 * w;
            total += w;
        }
        Progress {
            percent: (sum / total).round() as i64,
            computed: true,
        }
    }

    /// 進捗を見る期間：自分の期間、なければ（親なら）子の範囲
    pub fn progress_span(&self, t: &Task) -> Option<(String, String)> {
        let s = Self::span_of(t);
        if let (Some(a), Some(b)) = (&s.start, &s.end)
            && a <= b
        {
            return Some((a.clone(), b.clone()));
        }
        if self.children(t.id).is_empty() {
            return None;
        }
        let sub = self.subtree_span(t)?;
        Some((sub.start?, sub.end?))
    }

    /// イナズマ線の判定：期間の平日のうち、進捗の割合だけこなしたとみなして今日と比べる。
    /// 完了したタスクと期間のないタスクは None
    pub fn pace(&self, t: &Task, today: &str) -> Option<Pace> {
        if t.status == TaskStatus::Done {
            return None;
        }
        let (start, end) = self.progress_span(t)?;
        let days = work_days(&start, &end);
        let n = days.len() as f64;
        let k = self.progress(t).percent as f64 / 100.0 * n;
        let before = days.iter().filter(|d| d.as_str() < today).count() as f64;
        let upto = before
            + if days.iter().any(|d| d == today) {
                1.0
            } else {
                0.0
            };
        let eps = 1e-6;
        Some(if k < before - eps {
            Pace::Behind
        } else if k > upto + eps {
            Pace::Ahead
        } else {
            Pace::OnTrack
        })
    }

    pub fn alerts_of(t: &Task, today: &str) -> TaskAlerts {
        if t.status == TaskStatus::Done {
            return TaskAlerts::default();
        }
        let overdue = t.planned_end.as_deref().is_some_and(|e| e < today);
        TaskAlerts {
            overdue,
            late_start: !overdue
                && t.status == TaskStatus::Todo
                && t.planned_start.as_deref().is_some_and(|s| s < today),
            next_overdue: t.next_action_date.as_deref().is_some_and(|d| d < today),
        }
    }

    /// 詰め込みすぎの期間（ほかの期間を含む広い期間は省き、いちばん狭いものだけ）
    pub fn overloaded_periods(&self, tasks: &[Task], day_min: i64, today: &str) -> Vec<Overload> {
        struct Item {
            id: i64,
            start: String,
            end: String,
            remaining: i64,
        }
        let mut items = Vec::new();
        for t in tasks {
            let skip = t.status == TaskStatus::Done
                || t.kind == TaskKind::External
                || t.estimate_min.is_none_or(|e| e <= 0)
                || self.has_descendant_estimate(t);
            if skip {
                continue;
            }
            let Some(l) = self.load(t) else { continue };
            if l.end.as_str() < today {
                continue;
            }
            let remaining = (t.estimate_min.unwrap_or(0) - t.actual_min).max(0);
            if remaining == 0 {
                continue;
            }
            let start = if l.start.as_str() > today {
                l.start
            } else {
                today.to_string()
            };
            items.push(Item {
                id: t.id,
                start,
                end: l.end,
                remaining,
            });
        }
        let mut starts: Vec<&String> = items.iter().map(|x| &x.start).collect();
        starts.sort();
        starts.dedup();
        let mut ends: Vec<&String> = items.iter().map(|x| &x.end).collect();
        ends.sort();
        ends.dedup();
        let mut bad = Vec::new();
        for a in &starts {
            for b in &ends {
                if b < a {
                    continue;
                }
                let inside: Vec<&Item> = items
                    .iter()
                    .filter(|x| &&x.start >= a && &&x.end <= b)
                    .collect();
                if inside.len() < 2 {
                    continue;
                }
                let total: i64 = inside.iter().map(|x| x.remaining).sum();
                let cap = weekdays_in(a, b) * day_min;
                if total > cap + 1 {
                    bad.push(Overload {
                        start: (*a).clone(),
                        end: (*b).clone(),
                        total_min: total,
                        capacity_min: cap,
                        task_ids: inside.iter().map(|x| x.id).collect(),
                    });
                }
            }
        }
        let narrowest: Vec<Overload> = bad
            .iter()
            .filter(|p| {
                !bad.iter().any(|q| {
                    q != *p
                        && q.start >= p.start
                        && q.end <= p.end
                        && (q.start > p.start || q.end < p.end)
                })
            })
            .cloned()
            .collect();
        let mut out = narrowest;
        out.sort_by(|p, q| p.start.cmp(&q.start));
        out
    }

    /// 画面の「要確認」（工数の記録漏れは DB を見るので別）
    pub fn alerts(&self, tasks: &[Task], day_min: i64, today: &str) -> Alerts {
        let mut a = Alerts {
            overdue: Vec::new(),
            late_start: Vec::new(),
            next_overdue: Vec::new(),
            broken_dependencies: Vec::new(),
            no_estimate: Vec::new(),
            too_heavy: Vec::new(),
            overloaded_periods: self.overloaded_periods(tasks, day_min, today),
        };
        for t in tasks.iter().filter(|t| t.kind == TaskKind::Own) {
            let x = Self::alerts_of(t, today);
            if x.overdue {
                a.overdue.push(t.id);
            }
            if x.late_start {
                a.late_start.push(t.id);
            }
            if x.next_overdue {
                a.next_overdue.push(t.id);
            }
            if self.needs_estimate(t) {
                a.no_estimate.push(t.id);
            }
            if self.too_heavy(t, day_min) {
                a.too_heavy.push(t.id);
            }
        }
        a.broken_dependencies = self
            .dependencies(tasks)
            .into_iter()
            .filter(|d| d.broken)
            .collect();
        a
    }

    /// 画面の「今日すること」
    pub fn today_list(&self, tasks: &[Task], today: &str) -> TodayList {
        let mut l = TodayList {
            date: today.to_string(),
            end: Vec::new(),
            next_action: Vec::new(),
            start: Vec::new(),
            during: Vec::new(),
        };
        for t in tasks {
            if t.kind == TaskKind::External || t.status == TaskStatus::Done {
                continue;
            }
            let is = |d: &Option<String>| d.as_deref() == Some(today);
            if is(&t.planned_end) {
                l.end.push(t.id);
            } else if is(&t.next_action_date) {
                l.next_action.push(t.id);
            } else if is(&t.planned_start) {
                l.start.push(t.id);
            } else if let (Some(s), Some(e)) = (&t.planned_start, &t.planned_end)
                && s.as_str() < today
                && today < e.as_str()
                && self.children(t.id).is_empty()
            {
                l.during.push(t.id);
            }
        }
        l
    }
}

/// 線表のバーの太さの段階（見積もりの大きさ）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadLevel {
    Light,
    Medium,
    Heavy,
    /// 見積もりがない
    Unknown,
    /// 他の人の作業（見積もりを求めない）
    Other,
}

/// 1 件のタスクについて、画面が表示に使う判定の結果
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskInfo {
    pub id: i64,
    /// バーにする期間（予定。なければ完了したタスクだけ実績）
    pub span: Span,
    /// 依存関係で使う日付（日付のない親は子の範囲）
    pub dep_dates: Span,
    /// 進捗の位置を決める期間（イナズマ線・進捗の塗り）
    pub pace_span: Option<Span>,
    /// 見積もり（分）。自分になければ子の合計
    pub estimate_min: Option<i64>,
    pub load: Option<Load>,
    pub load_level: LoadLevel,
    pub too_heavy: bool,
    pub needs_estimate: bool,
    pub progress: Progress,
    pub pace: Option<Pace>,
    pub alerts: TaskAlerts,
}

/// 画面に渡すもの一式。タスクと判定を同じ時点で読むので食い違わない
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Board {
    pub today: String,
    pub tasks: Vec<Task>,
    pub info: Vec<TaskInfo>,
    pub dependencies: Vec<Dependency>,
    pub alerts: Alerts,
    /// 今週の過ぎた平日で、勤務時間を記録していない日
    pub unrecorded_days: Vec<String>,
    pub today_list: TodayList,
}

impl Tree<'_> {
    /// 太いの下限以上なら太い、普通の下限以上なら普通、それより小さいと細い
    pub fn load_level(&self, t: &Task, heavy_from: i64, medium_from: i64) -> LoadLevel {
        if t.kind == TaskKind::External {
            return LoadLevel::Other;
        }
        match self.estimate(t) {
            None => LoadLevel::Unknown,
            Some(e) if e >= heavy_from => LoadLevel::Heavy,
            Some(e) if e >= medium_from => LoadLevel::Medium,
            Some(_) => LoadLevel::Light,
        }
    }

    pub fn info(&self, t: &Task, settings: &Settings, today: &str) -> TaskInfo {
        TaskInfo {
            id: t.id,
            span: Self::span_of(t),
            dep_dates: self.dep_dates(t),
            pace_span: self.progress_span(t).map(|(start, end)| Span {
                start: Some(start),
                end: Some(end),
            }),
            estimate_min: self.estimate(t),
            load: self.load(t),
            load_level: self.load_level(
                t,
                settings.load_heavy_from_min,
                settings.load_medium_from_min,
            ),
            too_heavy: self.too_heavy(t, settings.minutes_per_day),
            needs_estimate: self.needs_estimate(t),
            progress: self.progress(t),
            pace: self.pace(t, today),
            alerts: Self::alerts_of(t, today),
        }
    }
}

/// 今週の月曜から昨日までの平日で、勤務時間を記録していない日
pub fn unrecorded_this_week(conn: &Connection, today: &str) -> ServiceResult<Vec<String>> {
    let (Some(mon), Some(yesterday)) = (monday_of(today), day_before(today)) else {
        return Ok(Vec::new());
    };
    // 使い始める前の日は数えない（タスクを作った・勤務時間を記録した最初の日から）
    let first_use: Option<String> = conn.query_row(
        "SELECT MIN(d) FROM (SELECT MIN(substr(created_at, 1, 10)) AS d FROM task \
         UNION ALL SELECT MIN(date) FROM work_day)",
        [],
        |r| r.get(0),
    )?;
    let Some(first_use) = first_use else {
        return Ok(Vec::new());
    };
    let from = if first_use > mon { first_use } else { mon };
    if yesterday < from {
        return Ok(Vec::new());
    }
    let recorded: Vec<String> = work_service::list_days(conn, &from, &yesterday)?
        .into_iter()
        .map(|d| d.date)
        .collect();
    Ok(unrecorded_weekdays(&from, &yesterday, &recorded))
}

/// 画面に渡すもの一式を作る
pub fn board(conn: &Connection, today: &str) -> ServiceResult<Board> {
    super::parse_date(today)?;
    let tasks = task_service::list_tasks(conn)?;
    let settings = work_service::get_settings(conn)?;
    let (info, dependencies, alerts, today_list) = {
        let tree = Tree::new(&tasks);
        (
            tasks
                .iter()
                .map(|t| tree.info(t, &settings, today))
                .collect(),
            tree.dependencies(&tasks),
            tree.alerts(&tasks, settings.minutes_per_day, today),
            tree.today_list(&tasks, today),
        )
    };
    Ok(Board {
        today: today.to_string(),
        unrecorded_days: unrecorded_this_week(conn, today)?,
        tasks,
        info,
        dependencies,
        alerts,
        today_list,
    })
}

/// 期間の中の平日で、勤務時間を記録していない日（recorded は記録した日）
pub fn unrecorded_weekdays(from: &str, to: &str, recorded: &[String]) -> Vec<String> {
    if to < from {
        return Vec::new();
    }
    days_in(from, to)
        .into_iter()
        .filter(|d| is_weekday(d) && !recorded.contains(d))
        .collect()
}

/// その週の月曜
pub fn monday_of(d: &str) -> Option<String> {
    let date = super::parse_date(d).ok()?;
    let back = i64::from(date.weekday().to_monday_zero_offset());
    date.checked_sub(back.days()).ok().map(|x| x.to_string())
}

/// 前の日
pub fn day_before(d: &str) -> Option<String> {
    add_days(d, -1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::model::{NewTask, TaskPatch};
    use crate::service::task_service as ts;
    use rusqlite::Connection;

    fn add(conn: &Connection, title: &str, parent: Option<i64>, patch: TaskPatch) -> i64 {
        let t = ts::create_task(
            conn,
            NewTask {
                title: title.into(),
                parent_id: parent,
                inbox: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        ts::update_task(conn, t.id, patch).unwrap();
        t.id
    }

    fn dates(s: &str, e: &str) -> TaskPatch {
        TaskPatch {
            planned_start: Some(Some(s.into())),
            planned_end: Some(Some(e.into())),
            ..Default::default()
        }
    }

    #[test]
    fn weekdays_skip_weekends() {
        // 2026-11-30 は月曜
        assert_eq!(weekdays_in("2026-11-30", "2026-12-06"), 5);
        assert_eq!(weekdays_in("2026-12-05", "2026-12-06"), 2); // 平日がなければ日数
        assert_eq!(monday_of("2026-12-03").unwrap(), "2026-11-30");
        assert_eq!(
            unrecorded_weekdays("2026-11-27", "2026-12-01", &["2026-11-30".into()]),
            ["2026-11-27", "2026-12-01"]
        );
    }

    /// 予定のない作業中のタスクにはバーを作らない（着手日からバーにしない）。完了したら着手〜完了をバーにする
    #[test]
    fn span_uses_actual_dates_only_when_done() {
        let conn = db::open_in_memory().unwrap();
        let a = add(&conn, "A", None, TaskPatch::default());
        let doing = TaskPatch {
            status: Some(TaskStatus::Doing),
            ..Default::default()
        };
        let t = ts::update_task(&conn, a, doing).unwrap();
        assert_eq!(
            Tree::span_of(&t),
            Span {
                start: None,
                end: None
            }
        );
        let done = TaskPatch {
            status: Some(TaskStatus::Done),
            ..Default::default()
        };
        let t = ts::update_task(&conn, a, done).unwrap();
        let s = Tree::span_of(&t);
        assert!(s.start.is_some() && s.end.is_some());
    }

    #[test]
    fn progress_pace_and_alerts() {
        let conn = db::open_in_memory().unwrap();
        let p = add(&conn, "親", None, TaskPatch::default());
        // 月〜金の 5 日。水曜（12-02）の時点で 20% → 遅れ、60% → 予定どおり、80% → 進み
        let a = add(&conn, "A", Some(p), dates("2026-11-30", "2026-12-04"));
        let b = add(
            &conn,
            "B",
            Some(p),
            TaskPatch {
                estimate_min: Some(Some(600)),
                ..dates("2026-11-30", "2026-12-04")
            },
        );
        ts::update_task(
            &conn,
            a,
            TaskPatch {
                progress: Some(Some(20)),
                ..Default::default()
            },
        )
        .unwrap();
        let tasks = ts::list_tasks(&conn).unwrap();
        let tree = Tree::new(&tasks);
        let get = |id| tree.by_id[&id];
        assert_eq!(tree.pace(get(a), "2026-12-02"), Some(Pace::Behind));
        assert_eq!(tree.pace(get(a), "2026-11-30"), Some(Pace::OnTrack));
        // 子の見積もりがそろっていないので均等：(20 + 0) / 2
        assert_eq!(
            tree.progress(get(p)),
            Progress {
                percent: 10,
                computed: true
            }
        );
        let al = tree.alerts(&tasks, 480, "2026-12-02");
        assert_eq!(al.no_estimate, [a]); // 親は子の見積もりがあるので出ない
        assert!(al.too_heavy.is_empty()); // 600 分 < 5 日 × 480 分
        assert!(
            tree.alerts(&tasks, 100, "2026-12-02")
                .too_heavy
                .contains(&b)
        );
        let al = tree.alerts(&tasks, 480, "2026-12-07");
        assert_eq!(al.overdue.len(), 2);
        let today = tree.today_list(&tasks, "2026-12-02");
        assert_eq!(today.during, [a, b]);
        assert_eq!(tree.today_list(&tasks, "2026-12-04").end, [a, b]);
    }

    #[test]
    fn peer_links_state_and_order() {
        use crate::model::OwnSide;
        use crate::service::peer_link_service::PeerLink;
        let own = db::open_in_memory().unwrap();
        let peer = db::open_in_memory().unwrap();
        let mine = add(&own, "自分", None, dates("2026-12-01", "2026-12-03"));
        let theirs = add(&peer, "相手", None, dates("2026-12-02", "2026-12-05"));
        let own_tasks = ts::list_tasks(&own).unwrap();
        let pb = board(&peer, "2026-12-01").unwrap();
        let created = pb.tasks[0].created_at.clone();
        let link = |side, created_at: &str| PeerLink {
            own_id: mine,
            peer_path: "p".into(),
            peer_task_id: theirs,
            peer_created_at: created_at.into(),
            peer_title: "控え".into(),
            own_side: side,
        };
        let loaded = |_: &str| PeerSource::Loaded {
            tasks: &pb.tasks,
            info: &pb.info,
        };
        // 相手（12/5 まで）が先で自分（12/1 から）が後 → 順番が逆。名前はいまの名前
        let v = peer_link_views(&own_tasks, vec![link(OwnSide::Post, &created)], loaded);
        assert_eq!(
            (v[0].state, v[0].broken, v[0].peer_title.as_str()),
            (PeerLinkState::Ok, true, "相手")
        );
        // 自分（12/3 まで）が先で相手（12/2 から）が後 → これも逆
        let v = peer_link_views(&own_tasks, vec![link(OwnSide::Pre, &created)], loaded);
        assert!(v[0].broken);
        // 作った日時が違えば別のタスク（番号の使い回し）とみなして「見つからない」。名前は控え
        let v = peer_link_views(&own_tasks, vec![link(OwnSide::Post, "2000-01-01")], loaded);
        assert_eq!(
            (v[0].state, v[0].broken, v[0].peer_title.as_str()),
            (PeerLinkState::Missing, false, "控え")
        );
        let v = peer_link_views(&own_tasks, vec![link(OwnSide::Post, &created)], |_| {
            PeerSource::NotListed
        });
        assert_eq!(v[0].state, PeerLinkState::NotListed);
        let v = peer_link_views(&own_tasks, vec![link(OwnSide::Post, &created)], |_| {
            PeerSource::Unreadable
        });
        assert_eq!(v[0].state, PeerLinkState::Unreadable);
    }

    #[test]
    fn broken_dependency_and_overload() {
        let conn = db::open_in_memory().unwrap();
        let est = |m| TaskPatch {
            estimate_min: Some(Some(m)),
            ..dates("2026-12-01", "2026-12-02")
        };
        let a = add(&conn, "A", None, est(480));
        let b = add(&conn, "B", None, est(600));
        ts::add_dependency(&conn, a, b).unwrap();
        let tasks = ts::list_tasks(&conn).unwrap();
        let tree = Tree::new(&tasks);
        let deps = tree.dependencies(&tasks);
        assert_eq!(deps.len(), 1);
        assert!(deps[0].broken); // B が A の終わる前に始まる
        let over = tree.overloaded_periods(&tasks, 480, "2026-12-01");
        assert_eq!(over.len(), 1);
        assert_eq!(over[0].total_min, 1080);
        assert_eq!(over[0].capacity_min, 960);

        // 画面に渡す一式：判定がタスクごとにそろう
        let b = board(&conn, "2026-12-01").unwrap();
        assert_eq!(b.info.len(), 2);
        let ia = b.info.iter().find(|i| i.id == a).unwrap();
        assert_eq!(ia.load_level, LoadLevel::Heavy); // 480 分 ≥ 太いの下限（既定 480 分）
        assert_eq!(b.alerts.broken_dependencies.len(), 1);
        // 使い始めた日（タスクを作った日）より前は記録漏れに数えない
        assert!(b.unrecorded_days.is_empty());
        conn.execute(
            "UPDATE task SET created_at = '2026-11-20T09:00:00+09:00'",
            [],
        )
        .unwrap();
        let b = board(&conn, "2026-12-01").unwrap();
        assert_eq!(b.unrecorded_days, ["2026-11-30"]);
        conn.execute(
            "UPDATE task SET created_at = '2026-12-01T09:00:00+09:00'",
            [],
        )
        .unwrap();
        assert_eq!(
            unrecorded_this_week(&conn, "2026-12-03").unwrap(),
            ["2026-12-01", "2026-12-02"]
        );
    }
}
