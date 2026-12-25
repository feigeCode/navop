//! ACP 历史会话：拉列表、打开一条历史会话、渲染列表行。
//!
//! 方案 §7.1 要的是「内置 agent 会话 ∪ ACP 会话，统一列表」。所以这里只产出
//! 数据和**一份共用的行构造器**，摆在哪里（内建侧栏 / 工作台外壳）由调用方定。
//!
//! 三条纪律：
//! - 能力判定全走 `crate::acp::sessions` 的纯逻辑，渲染层不自己拍脑袋。
//! - 连接只有 `list`/`load`/`resume` 这类真请求才 take，其余时间留在原地。
//! - 异步回写按发起时捕获的世代 + 操作令牌判归属（不变量 5）。

use agent_client_protocol::schema::v1::SessionId as AcpSessionId;
use gpui::{Hsla, SharedString};

use super::*;
use crate::acp::{AcpSessionOpen, AcpSessionSummary, acp_session_open_kind};

/// 重载补全时从连接能力重新推一次打开方式。
///
/// 能力不会在一次 load 之间变化；抽出来是为了让重载路径与首次打开用同一判定。
fn open_kind_at_finish(
    capabilities: &agent_client_protocol::schema::v1::AgentCapabilities,
) -> Option<AcpSessionOpen> {
    acp_session_open_kind(capabilities)
}
/// 回到外部会话的走法（由 [`AgentChatView::plan_acp_reopen`] 判定）。
///
/// 两臂都带上**要重开的那条协议会话 id**，调用方据此设置 `acp_reopen_pending`：
/// 连接握手用哪个地址 load、握手回来后 `promote_pending_acp_session` 拿哪个地址比对，
/// 必须是同一个，否则历史回放对不上、屏幕空白。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AcpReopenPlan {
    /// 连接已经挂在这个 agent 上：直接把那条协议会话 `load` 回来。
    LoadHere(String),
    /// 需要重新握手：连接就绪后再 `load`。
    Reconnect(SharedString, String),
}

/// 一次 `session/list` 的可见状态。`None`（模型不存在）表示「这个后端不该显示 ACP 列表」，
/// 而不是「列表是空的」——后者是 `Some` + 空 `sessions`。
#[derive(Clone, Debug)]
pub(crate) struct AcpSessionListModel {
    pub(crate) sessions: Vec<AcpSessionSummary>,
    /// 请求在飞。渲染层据此区分「还没拉」和「拉完了是空的」。
    pub(crate) loading: bool,
    /// 上次失败的可见原因；清空表示上次是成功的。
    pub(crate) error: Option<String>,
}

impl AgentChatView {
    /// 当前后端是否该显示 ACP 历史会话区。
    ///
    /// 只看 `acp_sessions_supported`（agent 就绪时从连接能力缓存下来的），不看连接此刻
    /// 在不在——刷新过程中连接会被 take 走，那不该让列表闪掉。
    pub(crate) fn acp_session_list_visible(&self) -> bool {
        self.backend == Backend::Acp && self.acp_sessions_supported
    }

    /// 当前后端是否是 ACP（会话由外接 agent 管理）。
    ///
    /// 与 [`Self::acp_session_list_visible`] 分开：那个还要求 agent 声明了
    /// `session/list` 能力。这个只回答「后端是谁」，用来在能力缺失时给一句说明，
    /// 别让整个会话区凭空消失。
    pub(crate) fn backend_is_acp(&self) -> bool {
        self.backend == Backend::Acp
    }

    /// 给渲染层用的快照；不显示时是 `None`。
    pub(crate) fn acp_session_list_model(&self) -> Option<AcpSessionListModel> {
        self.acp_session_list_visible()
            .then(|| AcpSessionListModel {
                sessions: self.acp_sessions.clone(),
                loading: self.acp_sessions_loading,
                error: self.acp_sessions_error.clone(),
            })
    }

    /// 当前连接指向的 ACP 会话 id，用来把列表里那一条标成「正在用」。
    ///
    /// 要的是能拿去 `session/load` 的**协议**会话 id，和 `session/list` 给的 id
    /// 同一套；不是连接内部的 `acp:<uuid>` 事件流 id，那个永远对不上列表。
    pub(crate) fn acp_session_id_snapshot(&self) -> Option<String> {
        self.acp.as_ref().map(|acp| acp.protocol_session_id())
    }

    /// 把当前挂在外部 agent 上的会话写进会话列表。
    ///
    /// ACP 会话的历史在 agent 那边，本地 `history` 是空的；持久化层那条「空历史
    /// 就跳过」的规则会让这类会话永远进不了侧栏。所以这里单独落一行：地址 + 一个
    /// 可读标题（本地转录里的首条用户消息，没有就用 agent 名）。
    ///
    /// `mark_active` 只在**真有过动静**（一轮结束）时传 `true`，把侧栏时间顶到
    /// 当前；打开历史会话 / 接上 agent 这类被动落盘传 `false`，避免点一下就把
    /// 会话排到列表最前面。
    pub(crate) fn persist_acp_session(
        &mut self,
        uid: &str,
        mark_active: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(agent_id) = self.current_acp_id.clone() else {
            return;
        };
        let Some(session_id) = self.acp.as_ref().map(|acp| acp.protocol_session_id()) else {
            return;
        };
        if uid.trim().is_empty() || session_id.is_empty() {
            return;
        }
        let reference = agent_runtime::AcpSessionRef {
            agent_id: agent_id.to_string(),
            session_id,
        };
        let had_meaningful_session = self.external_session_title(uid).is_some()
            || self.acp_cached_transcripts.contains(uid)
            || persistence::load_snapshot(cx, uid)
                .is_some_and(|snapshot| !snapshot.history.is_empty() || snapshot.host.is_some());
        // 运行时会话也记住这个地址：之后任何一次本地落盘都不会把它抹掉，
        // 切到这条会话时也能凭它知道「这段对话归外部 agent 管」。
        let session_id = SessionId::from_string(uid.to_string());
        if let Some(session) = self.runtime.session(&session_id) {
            session.set_acp_ref(Some(reference.clone()));
            // agent 报的上下文占用一并落快照：快照里的 `context_tokens` 就是
            // 「这条会话现在用了多少」的持久化位置，历史趋势以后要画图表时再建
            // 专门的表，先把快照值记准。
            let usage = self
                .acp
                .as_ref()
                .and_then(|acp| acp.state().usage().cloned());
            if let Some(usage) = usage {
                session.set_context_tokens(Some(usage.used));
                // 顺手把这一次读数追加到用量流水：快照只留当前值，趋势靠流水。
                let window = (usage.size > 0).then_some(usage.size);
                let model = self
                    .acp
                    .as_ref()
                    .and_then(|acp| acp_model_option(&acp.state(), self.current_acp_id.as_ref()))
                    .map(|option| option.model.to_string());
                persistence::record_usage_sample(cx, uid, usage.used, window, model.as_deref());
            }
        }
        let title = self
            .agent_pushed_session_title()
            .or_else(|| self.external_session_title(uid))
            .unwrap_or_else(|| self.acp_agent_name(&agent_id).to_string());
        let workspace_root = self
            .session_roots
            .get(uid)
            .cloned()
            .unwrap_or_else(|| self.workspace_root.to_string_lossy().into_owned());
        // 落盘与 live 摘要用同一份时间：被动落盘（点开看一眼）时取回的是库里
        // 原有的时间，不会因为打开会话就把它顶到列表最前面；只有真有过动静才提。
        let host = had_meaningful_session
            .then(|| self.session_host_for_save(uid))
            .flatten();
        if let Some((saved_title, updated_at)) = persistence::save_acp_session_with_context(
            cx,
            uid,
            &title,
            Some(&workspace_root),
            host,
            reference,
            mark_active,
        ) {
            if let Some(session) = self
                .runtime
                .session(&SessionId::from_string(uid.to_string()))
            {
                session.set_title(Some(saved_title.clone()));
            }
            // live 摘要也要换上新标题：merge 时 live 的名字会覆盖落盘行，不更新它
            // 的话侧栏要等到重启才能看到 agent 取的新名字。
            self.upsert_live_summary(uid.to_string(), saved_title, updated_at);
        }
        self.reload_sessions(cx);
    }

    /// 回到一条「外部 agent 承载」的会话：把 agent 那边接回来。
    ///
    /// 本地只有地址（`AcpSessionRef`），历史在 agent 手上，所以走法由
    /// [`Self::plan_acp_reopen`] 判定，这里只负责把选定的路走完。
    pub(crate) fn reopen_acp_session(
        &mut self,
        uid: &str,
        reference: agent_runtime::AcpSessionRef,
        cx: &mut Context<Self>,
    ) {
        match self.plan_acp_reopen(uid, &reference, cx) {
            Some(AcpReopenPlan::LoadHere(session_id)) => {
                // 连接已经在这个 agent 上：`load` 会把历史带回来，不用重新握手。
                self.acp_reopen_pending = None;
                self.open_protocol_session(&session_id, self.workspace_root.clone(), cx);
            }
            Some(AcpReopenPlan::Reconnect(agent_id, session_id)) => {
                // 绕不开重新握手：`resume` 只接上下文、不回放历史，连上后再 load 一次。
                self.acp_reopen_pending = Some(session_id);
                self.select_acp_backend(agent_id, cx);
            }
            None => {}
        }
    }

    /// 判定「回到外部会话」的走法，本身不碰连接。
    ///
    /// agent 已经被移除等接不上的情况，写明原因并返回 `None`，不假装历史还在。
    /// 要重开的协议会话以**记忆**为准（`AiChatSettings.acp_sessions`，每次连接都会刷新），
    /// 只把快照里的地址当兜底：两者可能因写入时机不同而分叉，此时记忆更新，用旧地址会
    /// 让 agent 回到一条不含近期工作的旧会话。
    pub(super) fn plan_acp_reopen(
        &mut self,
        uid: &str,
        reference: &agent_runtime::AcpSessionRef,
        cx: &mut Context<Self>,
    ) -> Option<AcpReopenPlan> {
        let agent_id = SharedString::from(reference.agent_id.clone());
        if self.ready_acp_config(&agent_id).is_none() {
            self.push_system_to_session(
                uid,
                t!("AgentUi.acp_agent_unavailable", name = reference.agent_id).to_string(),
            );
            return None;
        }
        let session_id = AppSettings::current(cx)
            .ai_chat
            .remembered_acp_session(uid, agent_id.as_ref())
            .map(str::to_string)
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| reference.session_id.clone());
        self.remember_acp_protocol_session(uid, &agent_id, &session_id, cx);
        if self.backend == Backend::Acp
            && self.current_acp_id.as_ref() == Some(&agent_id)
            && self.acp.is_some()
        {
            return Some(AcpReopenPlan::LoadHere(session_id));
        }
        Some(AcpReopenPlan::Reconnect(agent_id, session_id))
    }

    /// 这段会话在本地转录里留下的第一条用户消息（标题来源）。
    fn external_session_title(&self, uid: &str) -> Option<String> {
        let transcript = if uid == self.current_session {
            Some(&self.transcript)
        } else {
            self.session_transcripts.get(uid)
        }?;
        transcript.first_user_text().map(str::to_string)
    }

    /// agent 自己给这条会话取的名字（`session/update` 的 `SessionInfoUpdate`）。
    ///
    /// agent 命名比「首条用户消息截断」准得多（它是看过整段对话后总结的），
    /// 所以只要当前连接指向的还是这条会话、agent 也真的推过标题，就用它的。
    /// 连接已指向别的会话（后台轮次收尾时常见的时机）时拿不到，退回本地推导。
    fn agent_pushed_session_title(&self) -> Option<String> {
        let acp = self.acp.as_ref()?;
        if acp.protocol_session_id().is_empty() {
            return None;
        }
        acp.state()
            .title()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_string)
    }

    /// 抹掉 ACP 列表状态：切后端、换 agent、能力不支持时调用。
    ///
    /// 顺带推进世代，让还在飞的响应写不进来——否则切走之后旧 agent 的列表会突然出现。
    pub(crate) fn clear_acp_sessions(&mut self) {
        self.acp_sessions.clear();
        self.acp_sessions_error = None;
        self.acp_sessions_loading = false;
        self.acp_sessions_supported = false;
        self.acp_sessions_generation = self.acp_sessions_generation.wrapping_add(1);
    }

    /// 换个世代的编号。
    fn next_acp_sessions_generation(&mut self) -> u64 {
        self.acp_sessions_generation = self.acp_sessions_generation.wrapping_add(1);
        self.acp_sessions_generation
    }

    /// 拉一次历史会话列表。
    ///
    /// 让路条件：连接不在、连不上、正在跑一轮、或已有 ACP 操作占用连接。让路而不是排队——
    /// 列表是环境信息，不是用户提交，晚一拍没有副作用，`activate_acp` 落地时也会再拉一次。
    pub(crate) fn reload_acp_sessions(&mut self, cx: &mut Context<Self>) {
        if !self.acp_session_list_visible() {
            return;
        }
        if self.acp_connecting
            || self.is_running
            || self.acp_session_has_foreground_turn(&self.current_session)
            || self.acp_session_transition.is_some()
        {
            return;
        }
        let Some(agent_id) = self.current_acp_id.clone() else {
            return;
        };
        let session_uid = self.current_session.clone();
        let Some(acp) = self.acp.take() else {
            return;
        };

        // 连接被 take 走了：用 `Listing` 相位把这个窗口公开出去，让提交排队而不是报「未连接」。
        let operation = self.begin_acp_session_transition_with_phase(
            agent_id.clone(),
            session_uid.clone(),
            AcpSessionTransitionPhase::Listing,
        );
        let generation = self.next_acp_sessions_generation();
        self.acp_sessions_loading = true;
        self.acp_sessions_error = None;
        let workspace_root = self.workspace_root.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = acp.list_all_sessions(Some(workspace_root)).await;
            let _ = this.update(cx, |this, cx| {
                this.finish_acp_session_listing(
                    operation,
                    generation,
                    agent_id,
                    session_uid,
                    acp,
                    result,
                    cx,
                );
            });
        })
        .detach();
    }

    fn finish_acp_session_listing(
        &mut self,
        operation: AcpOperationToken,
        generation: u64,
        agent_id: SharedString,
        session_uid: String,
        acp: AcpConnection,
        result: anyhow::Result<Vec<agent_client_protocol::schema::v1::SessionInfo>>,
        cx: &mut Context<Self>,
    ) {
        // 连接只在「槽位还空着、还是同一个 agent」时放回。否则说明已经有更新的操作接管了它，
        // 硬塞回去会把那条操作挤掉。
        let connection_restored =
            self.acp.is_none() && self.current_acp_id.as_ref() == Some(&agent_id);
        if connection_restored {
            self.acp = Some(acp);
        }
        let current_generation = generation == self.acp_sessions_generation;
        if !current_generation {
            // 迟到的旧响应：连接已经放回，结果丢掉。
            cx.notify();
            return;
        }
        self.acp_sessions_loading = false;
        if !self.is_current_acp_session_transition(operation, &agent_id, &session_uid) {
            cx.notify();
            return;
        }
        self.clear_acp_session_transition(operation);
        match result {
            Ok(sessions) => {
                self.acp_sessions = acp_session_summaries(&sessions);
                self.acp_sessions_error = None;
            }
            Err(error) => {
                self.acp_sessions_error = Some(
                    t!("AgentUi.acp_session_list_failed", error = error.to_string()).to_string(),
                );
            }
        }
        self.sync_composer(cx);
        cx.notify();
    }

    /// 打开一条历史会话。
    ///
    /// 走 `load` 还是 `resume` 由 agent 能力决定（`session/load` 能带回历史，优先）。
    /// 三条路：
    /// - 这条协议会话已经挂在某条内置会话上：切过去（切回会按它自己的地址重开）。
    /// - 当前会话还是白纸：就地接上（白纸没有可失的地址）。
    /// - 其它：把当前会话收成独立一条，另开一条空内置会话再挂上去——
    ///   **绝不**把当前会话的地址改写成它，否则上一段对话会从列表里被顶掉。
    pub(crate) fn open_acp_session(&mut self, acp_session_id: &str, cx: &mut Context<Self>) {
        if !self.acp_session_list_visible() {
            return;
        }
        let cwd = self
            .acp_sessions
            .iter()
            .find(|session| session.id == acp_session_id)
            .map(|session| session.cwd.clone())
            .unwrap_or_else(|| self.workspace_root.clone());
        if let Some(uid) = self.local_session_for_protocol_session(acp_session_id, cx) {
            if uid == self.current_session {
                self.open_protocol_session(acp_session_id, cwd, cx);
            } else {
                self.switch_session(&uid, cx);
            }
            return;
        }
        if self.current_acp_conversation_is_blank() {
            self.open_protocol_session(acp_session_id, cwd, cx);
            return;
        }
        self.archive_current_acp_conversation(cx);
        self.open_protocol_session(acp_session_id, cwd, cx);
    }

    /// ACP 后端的「新建对话」：一条内置会话 = 一条协议会话（对齐 Waku 的做法）。
    ///
    /// 新建就分配新 uid，旧会话原样留在 agent 那边，地址仍然记在旧 uid 上，之后
    /// 从侧栏切回去还能接上。以前这里是复用当前 uid 只换协议会话指针，记忆表一
    /// `insert` 旧地址就被顶掉，列表/快照/切回全找不回上一段对话。
    ///
    /// 两个例外：
    /// - 上次 `session/new` 失败：同一 uid 重试（那个地址本来就没建成）。
    /// - 正在 `Creating`：期间重复点击直接忽略。
    pub(crate) fn new_acp_conversation(&mut self, cx: &mut Context<Self>) {
        let Some(agent_id) = self.current_acp_id.clone() else {
            self.transcript.clear();
            self.transcript
                .push_system(t!("AgentUi.acp_not_connected").to_string());
            cx.notify();
            return;
        };
        let previous_uid = self.current_session.clone();
        let transition_phase = self.acp_session_transition_phase(&previous_uid);
        if transition_phase == Some(AcpSessionTransitionPhase::Creating) {
            return;
        }
        let retrying_failed_transition =
            transition_phase == Some(AcpSessionTransitionPhase::Failed);
        if self.acp.is_none() {
            self.transcript.clear();
            self.transcript
                .push_system(t!("AgentUi.acp_not_connected").to_string());
            cx.notify();
            return;
        }
        // 正在跑的轮次不取消：转入后台继续跑，输出继续落进这个会话的转录缓存。
        // 用户点「新建对话」意图是开新话题，不是杀掉正在生成的回答。
        for owner in self.acp_turn_owners.iter_mut() {
            if owner.session_uid == previous_uid {
                owner.backgrounded = true;
            }
        }
        // 排队提交只属于连接的**当前**协议会话（`start_acp_submission` 直接对连接
        // 发 prompt）；指针马上要换到新会话，旧 uid 的排队必须清掉，否则那些提交
        // 会被发进新会话里。
        self.pending_submissions.clear_session(&previous_uid);
        let session_uid = if retrying_failed_transition {
            self.set_session_running(&previous_uid, false, cx);
            previous_uid.clone()
        } else {
            self.archive_current_acp_conversation(cx)
        };
        let acp = self
            .acp
            .take()
            .expect("acp connection checked before archiving the conversation");
        let operation = self.begin_acp_session_transition(agent_id.clone(), session_uid.clone());
        self.transcript.clear();
        self.transcript
            .push_system(t!("AgentUi.creating_acp_session").to_string());
        self.set_composers_running(true, cx);
        self.sync_pending_preview(cx);
        self.request_scroll_to_bottom();
        cx.notify();
        let workspace_root = self.workspace_root.clone();
        cx.spawn(async move |this, cx| {
            let mut acp = Some(acp);
            let result = match acp.as_mut() {
                Some(connection) => connection.create_session(workspace_root).await,
                None => unreachable!("acp 连接在发起 session/new 前被取走"),
            };
            let _ = this.update(cx, |this, cx| {
                if !this.is_current_acp_session_transition(operation, &agent_id, &session_uid) {
                    if this.acp.is_none() {
                        this.acp = acp.take();
                    }
                    return;
                }
                this.set_composers_running(false, cx);
                this.acp = acp.take();
                this.transcript.clear();
                let protocol_session_id = this.acp.as_ref().map(|acp| acp.protocol_session_id());
                match result {
                    Ok(_) => {
                        this.clear_acp_session_transition(operation);
                        // 新建出来的会话也是这条内置会话当前指向的那条，
                        // 下次重连要回到它，而不是再开一条空的。
                        if let Some(protocol_session_id) = protocol_session_id.as_deref() {
                            this.remember_acp_protocol_session(
                                &session_uid,
                                &agent_id,
                                protocol_session_id,
                                cx,
                            );
                        }
                        // 新会话作为独立一条落盘：重启后侧栏还能回到这里。
                        this.persist_acp_session(&session_uid, false, cx);
                        // 刚建好的会话要立刻出现在会话列表里：以前只有手动点刷新
                        // 或重连才会拉列表，用户会以为压根没建成。
                        this.reload_acp_sessions(cx);
                        // 后台轮次还在飞时不推进队列：`start_next_pending` 先看
                        // running_sessions，还在跑就直接 Blocked；终态后
                        // `advance_acp_pending_after_terminal` 会补发。
                        this.start_next_pending(&session_uid, cx);
                    }
                    Err(err) => {
                        this.mark_acp_session_transition_failed(operation, &agent_id, &session_uid);
                        this.transcript.push_system(
                            t!("AgentUi.create_acp_session_failed", error = err).to_string(),
                        );
                    }
                }
                this.request_scroll_to_bottom();
                this.sync_pending_preview(cx);
                this.sync_composer(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 把当前 ACP 会话收成独立一条，并开一条新的空内置会话（不建协议会话）。
    ///
    /// 返回新会话 uid。协议会话由调用方随后决定：`session/new`（新建对话）或
    /// `load`/`resume`（打开历史会话）。
    fn archive_current_acp_conversation(&mut self, cx: &mut Context<Self>) -> String {
        let previous_uid = self.current_session.clone();
        // 地址先落盘：旧会话仍然活在 agent 那边，列表与切回都靠这条地址。
        // 必须在协议指针还指着它时写（`persist_acp_session` 取的是连接的当前会话）。
        self.persist_acp_session(&previous_uid, false, cx);
        // 屏上转录交给缓存：后台轮次的后续输出靠它接住。
        // 来源记成 agent 那侧：同一条 uid 接下来不会再用这份转录当本地历史。
        let mut fresh = AgentTranscript::new();
        fresh.set_resource_context(&self.resources);
        let transcript = std::mem::replace(&mut self.transcript, fresh);
        self.cache_agent_session_transcript(previous_uid.clone(), transcript);
        self.trim_session_transcripts();
        // 「重开地址」的待接指针属于旧会话，不能带进新会话。
        self.acp_reopen_pending = None;
        self.start_fresh_session(cx);
        self.current_session.clone()
    }

    /// 当前 ACP 会话是不是一张「什么都没发生过」的白纸。
    ///
    /// 只有白纸才允许被「打开历史会话」就地接管：接管意味着改写它的地址，白纸
    /// 没有可失的地址。判定刻意保守——转录里有任何对话、有排队、有缓存转录、
    /// 有在飞轮次，都算不是白纸。
    fn current_acp_conversation_is_blank(&self) -> bool {
        let uid = self.current_session.as_str();
        !self.transcript.has_conversation()
            && !self.running_sessions.contains(uid)
            && !self.acp_session_has_foreground_turn(uid)
            && self.pending_submissions.items(uid).is_empty()
            && !self.acp_cached_transcripts.contains(uid)
    }

    /// 这条协议会话是不是已经有一条内置会话在指向它。
    ///
    /// 先查设置里的记忆（跨重启有效），再用会话列表确认那条会话还在、没被关闭：
    /// 只凭记忆就切过去，可能切到一条已经删掉的会话。
    fn local_session_for_protocol_session(
        &self,
        acp_session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let agent_id = self.current_acp_id.as_ref()?;
        let uid = AppSettings::current(cx)
            .ai_chat
            .local_session_for_acp_session(agent_id, acp_session_id)?
            .to_string();
        if self.closed_sessions.contains(&uid)
            || !self.sessions.iter().any(|session| session.id == uid)
        {
            return None;
        }
        Some(uid)
    }

    /// 打开一条协议会话（列表点击与重开外部会话共用）。
    ///
    /// 不再要求 `session/list` 可见：那是列表 UI 的前提，不是 `load` 的前提——
    /// 重开一条落盘的会话时手上根本没有列表，但 agent 支持 `load` 时仍然要把
    /// 历史带回来。真正的能力判定在 `acp_session_open_kind`（拿不到打开方式就
    /// 什么也不做，不变量 11）。
    pub(crate) fn open_protocol_session(
        &mut self,
        acp_session_id: &str,
        cwd: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.is_running || self.acp_session_has_foreground_turn(&self.current_session) {
            return;
        }
        if self.acp_connecting || self.acp_session_transition.is_some() {
            return;
        }
        let Some(capabilities) = self
            .acp
            .as_ref()
            .map(|acp| acp.state().agent_capabilities().clone())
        else {
            return;
        };
        // 能力缺失就不给入口（不变量 11）：拿不到打开方式时点击应当是哑的，而不是一定失败。
        let Some(open_kind) = acp_session_open_kind(&capabilities) else {
            return;
        };
        let Some(agent_id) = self.current_acp_id.clone() else {
            return;
        };
        let session_uid = self.current_session.clone();
        let Some(mut acp) = self.acp.take() else {
            return;
        };

        let operation = self.begin_acp_session_transition(agent_id.clone(), session_uid.clone());
        let target = AcpSessionId::new(acp_session_id);
        // 只清这个内置会话自己的轮次归属：别的会话（后台继续跑的旧对话）的
        // 归属仍然有效，清掉它们的输出就没人认领了。
        self.acp_turn_owners
            .retain(|owner| owner.session_uid != session_uid);
        // `session/load` 会把整段历史重放成一批 `session/update`，它们不属于任何一轮：
        // 连接层要靠回放窗口才认得出，视图这边要靠同一个轮次 id 才敢放行。窗口必须在
        // 请求发出**之前**开——回放是随请求一起推过来的。
        let replay_turn = acp.begin_history_replay();
        self.acp_history_replay = Some(AcpHistoryReplay {
            event_session_id: acp.session_id(),
            session_uid: session_uid.clone(),
            turn_id: replay_turn,
        });
        self.acp_sessions_error = None;
        // 旧转录不能留在屏上：load 会回放历史，resume 从当前状态继续，两者都不该和上一段混排。
        self.transcript.clear();
        self.transcript.set_acp_status(
            t!(
                "AgentUi.acp_session_opening",
                name = self.acp_agent_name(&agent_id)
            )
            .to_string(),
        );
        self.set_running(false, cx);
        self.set_composers_running(true, cx);
        self.sync_pending_preview(cx);
        self.sync_composer(cx);
        self.request_scroll_to_bottom();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = match open_kind {
                AcpSessionOpen::Load => acp.load_session(target, cwd).await.map(|_| ()),
                AcpSessionOpen::Resume => acp.resume_session(target, cwd).await.map(|_| ()),
            };
            let _ = this.update(cx, |this, cx| {
                this.finish_acp_session_open(operation, agent_id, session_uid, acp, result, cx);
            });
        })
        .detach();
    }

    fn finish_acp_session_open(
        &mut self,
        operation: AcpOperationToken,
        agent_id: SharedString,
        session_uid: String,
        acp: AcpConnection,
        result: anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_current_acp_session_transition(operation, &agent_id, &session_uid) {
            // 会话已经切走/关掉了：不把连接塞回去，它属于更新那条操作。
            return;
        }
        self.set_composers_running(false, cx);
        match result {
            Ok(()) => {
                // 回放期间丢过事件：再 load 一次补全。只补一次；第二次仍丢就
                // 认了——agent 那边每次重放都溢出时，无限重载只会更糟。
                let replay_lagged = self.acp_replay_lagged;
                self.acp_replay_lagged = false;
                if replay_lagged && self.acp_replay_retries == 0 {
                    self.acp_replay_retries = 1;
                    let protocol_session_id = acp.protocol_session_id();
                    tracing::warn!(
                        %protocol_session_id,
                        "ACP history replay lagged; reloading the session once"
                    );
                    // 不把连接塞回去也不清 transition：直接再走一次 load，
                    // 走的还是同一个 operation。
                    let replay_turn = acp.begin_history_replay();
                    self.acp_history_replay = Some(AcpHistoryReplay {
                        event_session_id: acp.session_id(),
                        session_uid: session_uid.clone(),
                        turn_id: replay_turn,
                    });
                    self.transcript.clear();
                    self.transcript.set_acp_status(
                        t!(
                            "AgentUi.acp_session_opening",
                            name = self.acp_agent_name(&agent_id)
                        )
                        .to_string(),
                    );
                    self.set_composers_running(true, cx);
                    let cwd = self.workspace_root.clone();
                    cx.spawn(async move |this, cx| {
                        let target = AcpSessionId::new(protocol_session_id);
                        let mut acp = acp;
                        let result = match open_kind_at_finish(acp.state().agent_capabilities()) {
                            Some(AcpSessionOpen::Load) => {
                                acp.load_session(target, cwd).await.map(|_| ())
                            }
                            Some(AcpSessionOpen::Resume) => {
                                acp.resume_session(target, cwd).await.map(|_| ())
                            }
                            None => Ok(()),
                        };
                        let _ = this.update(cx, |this, cx| {
                            this.finish_acp_session_open(
                                operation,
                                agent_id,
                                session_uid,
                                acp,
                                result,
                                cx,
                            );
                        });
                    })
                    .detach();
                    cx.notify();
                    return;
                }
                if replay_lagged {
                    tracing::warn!("ACP history replay lagged twice; giving up on the refill");
                }
                self.acp_replay_retries = 0;
                self.clear_acp_session_transition(operation);
                let receiver = acp.subscribe();
                let session_id = acp.session_id();
                let protocol_session_id = acp.protocol_session_id();
                self.acp = Some(acp);
                self.acp_turn_owners
                    .retain(|owner| owner.session_uid != session_uid);
                self._event_task = Self::spawn_event_pump(receiver, Some(session_id), cx);
                self.transcript.clear_acp_status();
                self.acp_sessions_error = None;
                // 手动打开历史会话之后，这个内置会话就指向它了：下次重连要回到这条。
                self.remember_acp_protocol_session(
                    &session_uid,
                    &agent_id,
                    &protocol_session_id,
                    cx,
                );
                // 从 agent 自己的列表里挑中的会话，同样要留在侧栏会话列表里。
                // 这是「点开看一眼」，不是活跃：不顶时间。
                self.persist_acp_session(&session_uid, false, cx);
                // `activate_acp` 里那次列表刷新会被正在进行的 load 挡下（连接被占着），
                // 这里补一次：历史摆上屏幕之后，会话列表也该跟上。
                self.reload_acp_sessions(cx);
                // 切回来时被挡下的排队提交（指针不在本会话上，见
                // `acp_session_points_at`）现在可以发了。
                self.start_next_pending(&session_uid, cx);
            }
            Err(error) => {
                let message =
                    t!("AgentUi.acp_session_open_failed", error = error.to_string()).to_string();
                self.acp_sessions_error = Some(message.clone());
                self.mark_acp_session_transition_failed(operation, &agent_id, &session_uid);
                self.acp = Some(acp);
                self.transcript.set_acp_status(message);
            }
        }
        self.sync_pending_preview(cx);
        self.sync_composer(cx);
        self.request_scroll_to_bottom();
        cx.notify();
    }
}

/// 一行 ACP 会话的视觉 + 交互。调用方给 id 和点击回调，避免这里绑死在某个 Entity 上。
///
/// ponytail: 只显示标题（空标题退回 id）和「外部会话」来源标记，不显示 `updated_at`——
/// 协议给的是 ISO 8601 字符串，而内置会话那行显示的是相对时间；为了不引时间库也不假装
/// 「刚刚」，这里先不显示时间。要显示时把两边的格式统一了再做。
pub(crate) fn acp_session_row(
    theme: &AgentChatTheme,
    summary: &AcpSessionSummary,
    selected: bool,
    element_id: SharedString,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
    let hover = theme.hover_background();
    v_flex()
        .id(element_id)
        .w_full()
        .px_2()
        .py_1p5()
        .gap_0p5()
        .rounded(theme.surface_radius)
        .cursor_pointer()
        .when(selected, |this| this.bg(theme.panel_hover))
        .hover(move |style| style.bg(hover))
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(theme.foreground)
                .child(summary.label().to_string()),
        )
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(
                    Icon::new(IconName::ExternalLink)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
                .child(t!("AgentUi.acp_session_external").to_string()),
        )
        .on_click(on_click)
        .into_any_element()
}

/// ACP 区的空/加载/失败提示。没有可显示的东西时返回 `None`（不渲染空壳）。
///
/// `has_rows` 决定要不要把「一条都没有」也算作需要提示——列表非空时不该再插一行空态。
pub(crate) fn acp_session_placeholder(
    theme: &AgentChatTheme,
    danger: Hsla,
    loading: bool,
    error: Option<&str>,
    has_rows: bool,
) -> Option<gpui::AnyElement> {
    let (text, color) = match (error, loading, has_rows) {
        (Some(error), _, _) => (error.to_string(), danger),
        (None, true, _) => (
            t!("AgentUi.acp_session_listing").to_string(),
            theme.muted_foreground,
        ),
        (None, false, false) => (
            t!("AgentUi.acp_sessions_empty").to_string(),
            theme.muted_foreground,
        ),
        (None, false, true) => return None,
    };
    Some(
        div()
            .w_full()
            .px_2()
            .py_2()
            .text_xs()
            .text_color(color)
            .child(text)
            .into_any_element(),
    )
}

/// ACP 区的小标题 + 刷新按钮。
///
/// 手工分组而不是给内置会话行加前缀：内置会话和 ACP 会话是两套持久化，视觉上分开更诚实，
/// 但要挨着放，用户一眼能看到「哪些在 navop 里、哪些在外面」。
pub(crate) fn acp_session_section_header(
    theme: &AgentChatTheme,
    element_id: SharedString,
    on_refresh: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .gap_1()
        .px_2()
        .pt_2()
        .pb_0p5()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t!("AgentUi.acp_sessions_section").to_string()),
        )
        .child(
            IconButton::new(element_id, IconName::Refresh)
                .role(IconButtonRole::Compact)
                .tooltip(t!("AgentUi.acp_session_refresh").to_string())
                .on_click(on_refresh),
        )
        .into_any_element()
}
