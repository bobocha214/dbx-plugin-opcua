(function () {
  "use strict";

  // Identity — must match manifest.json. Used to tell OPC UA connections apart from
  // other plugins' connections (e.g. a Modbus device) in the host's connection list.
  var PLUGIN_ID = "io.github.yuzhi.opcua";
  var PROVIDER_ID = "io.github.yuzhi.opcua.connection";
  var DB_TYPE = "opcua";

  var WATCH_KEY_PREFIX = "dbx-opcua-watch:";

  // ----------------------------------------------------------------------
  // DBX Host API bridge.
  // The connection itself is managed by DBX (connection-provider); the UI never sees
  // host/port/credentials — getConnections() returns a desensitized summary only.
  // ----------------------------------------------------------------------
  function invoke(method, params, timeoutMs) {
    if (!window.dbxPlugin || typeof window.dbxPlugin.invoke !== "function") {
      return Promise.reject(
        new Error("window.dbxPlugin.invoke 不可用：请在 DBX 宿主中运行此界面。")
      );
    }
    return window.dbxPlugin.invoke(method, params || {}, { timeoutMs: timeoutMs || 15000 });
  }

  // Some hosts return the full JSON-RPC envelope; others return result directly.
  function unwrap(res) {
    if (res && typeof res === "object" && Object.prototype.hasOwnProperty.call(res, "result")) {
      return res.result;
    }
    return res;
  }

  function msg(e) {
    if (!e) return "未知错误";
    if (typeof e === "string") return e;
    return e.message || String(e);
  }

  // ----------------------------------------------------------------------
  // State
  // ----------------------------------------------------------------------
  var state = {
    connectionId: "",
    connections: [], // all connections reported by the host
    devices: [],     // plugin-managed OPC UA devices (endpoint lives here, not in DBX)
    deviceId: "",    // device currently loaded in the form
    deviceActive: "", // device the current DBX connection is bound to, per the sidecar
    connectingId: "", // device whose handshake is in flight (list shows 连接中…)
    deviceEpoch: 0,   // bumped on every successful switch; stale reads are dropped
    nodes: {},       // nodeId -> { data, expanded, loaded, li, childUl }
    watch: [],       // [{ nodeId, displayName, browseName, dataType, value, status, sourceTimestamp }]
    watchEls: {},    // nodeId -> { row, v, dt }
    lasts: {},       // nodeId -> last read result (also for points not in the watch list)
    selected: "",    // nodeId currently shown in the right-hand detail pane
    dtDirty: false,  // user picked a write data type by hand -> stop auto-following
    polling: false,
    tickBusy: false,
    timer: null,
    editingNodeId: "", // point whose inline write row is open in the board
    suppressClick: false, // swallow the click that follows a custom drag
  };

  var $ = function (id) { return document.getElementById(id); };
  var tree = $("tree");
  var detail = $("detail");
  var watchList = $("watchList");
  var boardPane = $("boardPane");
  var dropHint = $("dropHint");
  var layoutEl = $("layout");
  var treePane = $("treePane");
  var detailPane = $("detailPane");

  function setStatus(text, cls) {
    var el = $("status");
    el.textContent = text;
    el.className = "status" + (cls ? " " + cls : "");
  }

  // The top bar is a status strip: it names the connection the host gave us
  // instead of asking the user to pick one on every load.
  function setConnLabel(text, title) {
    var el = $("connName");
    if (!el) return;
    el.textContent = text || "未选择连接";
    el.title = title || text || "未选择连接";
  }

  /// Promise-based in-page confirmation. Returns false when the dialog cannot be
  /// shown, so callers never proceed on a missing answer.
  function askConfirm(title, text, okLabel, danger) {
    var modal = $("modal");
    if (!modal) return Promise.resolve(false);
    return new Promise(function (resolve) {
      var ok = $("modalOk");
      var cancel = $("modalCancel");
      $("modalTitle").textContent = title || "确认";
      $("modalText").textContent = text || "";
      ok.textContent = okLabel || "确定";
      ok.classList.toggle("danger", !!danger);
      modal.classList.remove("hidden");

      function cleanup() {
        modal.classList.add("hidden");
        ok.removeEventListener("click", onOk);
        cancel.removeEventListener("click", onCancel);
        modal.removeEventListener("click", onBackdrop);
        document.removeEventListener("keydown", onKey);
      }
      function settle(value) { cleanup(); resolve(value); }
      function onOk() { settle(true); }
      function onCancel() { settle(false); }
      function onBackdrop(ev) { if (ev.target === modal) settle(false); }
      function onKey(ev) {
        if (ev.key === "Escape") { ev.preventDefault(); ev.stopPropagation(); settle(false); }
        else if (ev.key === "Enter") { ev.preventDefault(); settle(true); }
      }
      ok.addEventListener("click", onOk);
      cancel.addEventListener("click", onCancel);
      modal.addEventListener("click", onBackdrop);
      document.addEventListener("keydown", onKey);
      ok.focus();
    });
  }

  function shortId(id) {
    if (!id) return "";
    return id.length > 14 ? id.slice(0, 12) + "…" : id;
  }

  function toast(t, isErr) {
    var el = $("toast");
    el.textContent = t;
    el.className = "toast show" + (isErr ? " err" : "");
    setTimeout(function () { el.className = "toast"; }, 2800);
  }

  function esc(s) {
    return String(s === null || s === undefined ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function fmtValue(v) {
    if (v === null || v === undefined) return "(null)";
    if (typeof v === "object") return JSON.stringify(v);
    return String(v);
  }

  // ----------------------------------------------------------------------
  // Connections
  //
  // getConnections() returns a *desensitized* summary across ALL plugins. Per the
  // plugin SDK the summary shape is roughly { id, providerId, name, label } — it has
  // no dbType/dialect field, so a naive `dbType === "opcua"` filter never matches and
  // silently falls back to conns[0], which is how a Modbus device ended up selected.
  // We match on any id/type-ish field containing "opcua", and never auto-select a
  // connection we could not identify as OPC UA.
  // ----------------------------------------------------------------------
  function connMatches(c) {
    if (!c) return false;
    var candidates = [
      c.providerId, c.provider_id, c.pluginId, c.plugin_id,
      c.connectionType, c.connection_type,
      c.databaseType, c.database_type,
      c.dbType, c.db_type,
      c.dialect, c.type, c.driver,
    ];
    for (var i = 0; i < candidates.length; i++) {
      var v = candidates[i];
      if (typeof v === "string" && v.toLowerCase().indexOf(DB_TYPE) >= 0) return true;
    }
    return false;
  }

  async function loadConnections() {
    try {
      var caps = window.dbxPlugin.capabilities || {};
      if (!caps.connectionsApi) return [];
      var list = null;
      if (typeof window.dbxPlugin.getConnections === "function") {
        list = await window.dbxPlugin.getConnections();
      } else if (
        window.dbxPlugin.connections &&
        typeof window.dbxPlugin.connections.list === "function"
      ) {
        list = await window.dbxPlugin.connections.list();
      }
      return Array.isArray(list) ? list : [];
    } catch (e) {
      return [];
    }
  }

  async function useConnection(id) {
    if (!id) { toast("请提供连接 ID", true); return; }
    var known = null;
    for (var i = 0; i < state.connections.length; i++) {
      if (state.connections[i].id === id) { known = state.connections[i]; break; }
    }
    if (known && !connMatches(known)) {
      toast("该连接不是 OPC UA 连接（" + (known.name || known.label || id) + "），浏览可能失败", true);
    }

    state.connectionId = id;
    state.nodes = {};
    state.lasts = {};
    state.selected = "";
    state.devices = [];
    state.deviceId = "";
    state.deviceActive = "";
    tree.innerHTML = "";
    detail.innerHTML = '<p class="hint">在左侧树或中间点位区选择一个点位查看详情。</p>';

    loadWatch(id);
    renderWatch();

    var label = known ? (known.name || known.label || id) : id;
    setConnLabel(label + " · " + shortId(id), id);
    setStatus("已选择", "ok");

    // The connection itself carries no endpoint any more: resolve the device the
    // page should use, then browse. With a single saved device, reconnect it so a
    // reload lands where the user left off.
    await refreshDevices();
    var hostLive = !!(known && (known.connected || known.isConnected));
    if (!state.deviceActive && state.devices.length === 1 && state.devices[0].host) {
      var autoConnected = await connectDevice(state.devices[0].id);
      // An offline PLC used to end here: a toast, an empty tree, and no obvious
      // next step. The address that needs fixing lives in the device panel, so
      // open it instead of making the user hunt for it in the top bar.
      if (!autoConnected) openDevPanel(true);
    } else if (state.deviceActive) {
      hideTreeHint();
      await loadRoots();
    } else if (!state.devices.length && hostLive) {
      // Connections saved by an older version still carry their own endpoint, so
      // keep browsing them instead of telling the user to configure a device.
      hideTreeHint();
      await loadRoots();
    } else {
      showTreeHint();
    }
    if (state.polling) startPolling();
  }

  // ----------------------------------------------------------------------
  // Tree
  // ----------------------------------------------------------------------
  async function loadRoots() {
    if (!state.connectionId) return;
    try {
      var res = unwrap(await invoke("opcua/root", { id: state.connectionId }));
      var roots = (res && res.roots) || [];
      tree.innerHTML = "";
      roots.forEach(function (r) { addNode(r, tree); });
    } catch (e) {
      setStatus("加载失败", "err");
      toast("加载根节点失败：" + msg(e), true);
    }
  }

  function addNode(node, parentUl) {
    state.nodes[node.nodeId] = {
      data: node, expanded: false, loaded: false, li: null, childUl: null,
    };

    var li = document.createElement("li");
    var row = document.createElement("div");
    row.className = "node-row";
    row.dataset.nodeId = node.nodeId;

    // Points are dragged from the tree into the middle board.
    //
    // Native HTML5 drag is deliberately DISABLED here. With draggable=true,
    // Chromium starts a native drag a few pixels into the gesture; that fires
    // `pointercancel`, which aborts the pointer drag below, and in several host
    // webviews (WebView2 among them) the matching `drop` never arrives either —
    // so the point silently lands nowhere. Pointer events work everywhere, so
    // they are the only drag channel now.
    row.draggable = false;

    var tw = document.createElement("span");
    tw.className = "twisty";
    tw.textContent = "▸";

    var name = document.createElement("span");
    name.className = "node-name";
    name.textContent = node.displayName || node.browseName || node.nodeId;

    var badge = document.createElement("span");
    badge.className = "badge " + (node.nodeClass || "");
    badge.textContent = node.nodeClass || "";

    var id = document.createElement("span");
    id.className = "node-id";
    id.textContent = node.nodeId;

    row.appendChild(tw);
    row.appendChild(name);
    row.appendChild(badge);
    row.appendChild(id);

    // Variables are the writable "points" — offer a quick add-to-watch affordance.
    if (node.nodeClass === "Variable") {
      var add = document.createElement("button");
      add.className = "watch-add";
      add.textContent = "+";
      add.title = "加入监视列表";
      add.dataset.nodeId = node.nodeId;
      add.addEventListener("click", function (ev) {
        ev.stopPropagation();
        addWatch(node);
      });
      row.appendChild(add);
    }

    // Dragging out of the tree is the primary way to add a point. Native HTML5
    // DnD is unreliable (and in some host webviews disabled outright), so rows
    // also start a pointer-based drag that always works.
    row.dataset.dragLabel = node.displayName || node.browseName || node.nodeId;
    row.addEventListener(EV_DOWN, function (ev) {
      if (ev.button !== 0) return;
      if (ev.target && ev.target.closest && ev.target.closest(".watch-add, .twisty")) return;
      startPointerDrag(ev, node.nodeId, row);
    });

    // Keyboard/mouse alternative to dragging: double click adds a Variable.
    row.addEventListener("dblclick", function (ev) {
      ev.stopPropagation();
      if (node.nodeClass === "Variable") { addWatch(node); return; }
      toggleExpand(node.nodeId);
    });

    row.addEventListener("click", function (ev) {
      ev.stopPropagation();
      // The second click of a double click is handled by the dblclick handler.
      if (ev.detail > 1) return;
      // A drag ends with a click on the row it started from — ignore that one.
      if (state.suppressClick) { state.suppressClick = false; return; }
      selectNode(node.nodeId);
      toggleExpand(node.nodeId);
    });

    li.appendChild(row);

    var childUl = document.createElement("ul");
    childUl.style.display = "none";
    li.appendChild(childUl);

    state.nodes[node.nodeId].li = li;
    state.nodes[node.nodeId].childUl = childUl;

    parentUl.appendChild(li);
    syncWatchButtons();
  }

  async function toggleExpand(nodeId) {
    var node = state.nodes[nodeId];
    if (!node) return;
    var tw = node.li.querySelector(".twisty");

    if (node.expanded) {
      node.childUl.style.display = "none";
      tw.textContent = "▸";
      node.expanded = false;
      return;
    }

    if (!node.loaded) {
      try {
        var res = unwrap(
          await invoke("opcua/browse", { id: state.connectionId, nodeId: nodeId })
        );
        var children = (res && res.children) || [];
        children.forEach(function (c) { addNode(c, node.childUl); });
        node.loaded = true;
      } catch (e) {
        toast("浏览失败：" + msg(e) + "（若提示未连接，请先在 DBX 中打开该连接）", true);
        return;
      }
    }
    node.childUl.style.display = "block";
    tw.textContent = "▾";
    node.expanded = true;
  }

  /// Read the watch board once, without starting or advertising the poller.
  /// Used right after a device switch so the board shows the new device's values
  /// instead of waiting for the next poll tick (or for the user to press 读取).
  async function readWatchOnce() {
    if (!state.connectionId || !state.watch.length) return;
    var epoch = state.deviceEpoch;
    try {
      var nodeIds = state.watch.map(function (i) { return i.nodeId; });
      var res = unwrap(
        await invoke("opcua/readMany", { id: state.connectionId, nodeIds: nodeIds }, 15000)
      );
      if (epoch !== state.deviceEpoch) return;
      applyValues((res && res.values) || []);
    } catch (e) {
      // Best effort: the board stays empty and the user can retry manually.
    }
  }

  // ----------------------------------------------------------------------
  // Selection — drives the tree highlight, the board highlight and the detail pane
  // ----------------------------------------------------------------------
  function selectNode(nodeId) {
    state.selected = nodeId || "";
    highlight(nodeId);
    renderDetail(nodeId);
  }

  function highlight(nodeId) {
    var prev = tree.querySelector(".node-row.selected");
    if (prev) prev.classList.remove("selected");
    var node = state.nodes[nodeId];
    if (node) node.li.querySelector(".node-row").classList.add("selected");

    Object.keys(state.watchEls).forEach(function (id) {
      var el = state.watchEls[id];
      if (!el) return;
      var on = id === nodeId;
      if (el.card) el.card.classList.toggle("selected", on);
      if (el.row) el.row.classList.toggle("selected", on);
    });
  }

  // Identity for the detail pane. Works for points restored from storage whose
  // tree row has never been browsed (state.nodes has no entry for them).
  function nodeInfo(nodeId) {
    var n = state.nodes[nodeId];
    var w = findItem(nodeId);
    var d = (n && n.data) || {};
    return {
      nodeId: nodeId,
      browseName: d.browseName || (w && w.browseName) || "",
      displayName: d.displayName || (w && w.displayName) || nodeId,
      nodeClass: d.nodeClass || (w ? "Variable" : ""),
    };
  }

  function lastDt(nodeId) {
    if (state.lasts[nodeId] && state.lasts[nodeId].dataType) return state.lasts[nodeId].dataType;
    var w = findItem(nodeId);
    return (w && w.dataType) || "";
  }

  // ----------------------------------------------------------------------
  // Detail panel
  // ----------------------------------------------------------------------
  function valueBoxHtml(res) {
    if (!res) return '<span class="hint">尚未读取。点击“读取”获取当前值。</span>';
    var val = res.value === null || res.value === undefined ? "(null)" : res.value;
    if (typeof val === "object") val = JSON.stringify(val);
    return (
      '<div class="big">' + esc(String(val)) + "</div>" +
      '<div class="meta">类型: ' + esc(res.dataType || "") +
      " · 状态: " + esc(res.status || "") +
      (res.sourceTimestamp ? " · 时间: " + esc(res.sourceTimestamp) : "") +
      "</div>"
    );
  }

  function refreshValueBox(nodeId) {
    var box = $("valueBox");
    if (!box || state.selected !== nodeId) return;
    box.innerHTML = valueBoxHtml(state.lasts[nodeId]);
    syncDt(nodeId);
  }

  // Follow the data type the server reports, unless the user picked one by hand.
  function syncDt(nodeId) {
    if (state.dtDirty) return;
    var sel = $("dt");
    var dt = lastDt(nodeId);
    if (!sel || !dt) return;
    for (var i = 0; i < sel.options.length; i++) {
      if (sel.options[i].value === dt) { sel.value = dt; return; }
    }
  }

  function renderDetail(nodeId) {
    if (!nodeId) {
      detail.innerHTML = '<p class="hint">在左侧树或中间点位区选择一个点位查看详情。</p>';
      return;
    }
    var info = nodeInfo(nodeId);
    var watched = !!findItem(nodeId);
    var isVar = info.nodeClass === "Variable";
    state.dtDirty = false;

    var html = '<div class="kv">';
    html += '<div class="k">NodeId</div><div class="v mono">' + esc(info.nodeId) + "</div>";
    html += '<div class="k">BrowseName</div><div class="v">' + esc(info.browseName) + "</div>";
    html += '<div class="k">DisplayName</div><div class="v">' + esc(info.displayName) + "</div>";
    html += '<div class="k">NodeClass</div><div class="v">' + esc(info.nodeClass) + "</div>";
    html += "</div>";

    if (!isVar) {
      detail.innerHTML = html + '<p class="hint">只有 Variable 点位可以读取与写入。</p>';
      return;
    }

    html += '<button id="watchBtn" class="watch-btn">' +
      (watched ? "移出点位区" : "加入点位区") + "</button>";
    html += '<div class="section-label">当前值</div>';
    html += '<div class="value-box" id="valueBox">' + valueBoxHtml(state.lasts[nodeId]) + "</div>";
    html += '<button id="readBtn">读取</button>';

    html += '<div class="section-label">写入</div>';
    html +=
      '<div class="write-form">' +
      '<div class="wf-row"><span class="wf-lbl">类型</span>' +
      '<select id="dt">' + dtypeOptions(lastDt(nodeId)) + "</select></div>" +
      '<input id="wv" type="text" placeholder="要写入的值" spellcheck="false" />' +
      '<div class="wf-row"><button id="writeBtn">写入</button>' +
      '<div id="writeRes" class="hint"></div></div>' +
      "</div>";
    html += '<p class="hint" style="margin:8px 0 0;">点击「写入」才下发；点位区卡片内也可就地改值。</p>';
    detail.innerHTML = html;

    $("watchBtn").addEventListener("click", function () {
      if (findItem(nodeId)) { removeWatch(nodeId); } else { addWatch(info); }
    });
    $("readBtn").addEventListener("click", function () { readValue(nodeId); });
    $("writeBtn").addEventListener("click", function () { writeValue(nodeId); });
    $("dt").addEventListener("change", function () { state.dtDirty = true; });
    $("wv").addEventListener("keydown", function (e) {
      if (e.key === "Enter") { e.preventDefault(); writeValue(nodeId); }
    });
    syncDt(nodeId);
  }

  // Data types the sidecar can build a Variant for. "Auto" asks the backend to read the
  // node's DataType attribute, which is the default: hand-picking a type that disagrees
  // with the server only ever produces BadTypeMismatch.
  var WRITE_TYPES = [
    "Boolean", "SByte", "Byte", "Int16", "UInt16", "Int32", "UInt32",
    "Int64", "UInt64", "Float", "Double", "String",
  ];

  function dtypeOptions(selected) {
    var known = WRITE_TYPES.indexOf(selected) >= 0;
    var html = '<option value="Auto"' + (known ? "" : " selected") + ">自动（按服务器类型）</option>";
    WRITE_TYPES.forEach(function (t) {
      html += '<option value="' + t + '"' + (t === selected ? " selected" : "") + ">" + t + "</option>";
    });
    return html;
  }

  // Human readable reason for a write the server rejected.
  var WRITE_HINTS = {
    BadTypeMismatch: "值类型与节点要求的类型不匹配",
    BadNotWritable: "该节点不可写（只读点位或 PLC 侧未开放写权限）",
    BadUserAccessDenied: "权限不足，当前用户不允许写入该节点",
    BadNodeIdUnknown: "节点不存在",
    BadOutOfRange: "值超出节点允许范围",
    BadWriteNotSupported: "该节点不支持写入",
    BadNotConnected: "会话已断开，请在 DBX 中重新打开连接",
  };

  // The backend returns { success, status, message }. `success` is authoritative: a Bad
  // status code used to be rendered as a green "已写入", which looked like the write had
  // worked while the PLC value never changed.
  function writeFailText(res) {
    var status = (res && res.status) || "Unknown";
    var hint = (res && res.message) || WRITE_HINTS[status] || "";
    return hint ? status + "（" + hint + "）" : status;
  }

  function readValueText(nodeId) {
    var last = state.lasts[nodeId];
    if (!last) return null;
    return fmtValue(last.value);
  }

  async function readValue(nodeId) {
    try {
      var res = unwrap(await invoke("opcua/read", { id: state.connectionId, nodeId: nodeId })) || {};
      state.lasts[nodeId] = res;
      var item = findItem(nodeId);
      if (item) {
        item.value = res.value;
        item.dataType = res.dataType || item.dataType;
        item.status = res.status || "";
        item.sourceTimestamp = res.sourceTimestamp || "";
        paintItem(nodeId);
      }
      refreshValueBox(nodeId);
    } catch (e) {
      var box = $("valueBox");
      if (box) box.innerHTML = '<span class="hint">读取失败：' + esc(msg(e)) + "</span>";
    }
  }

  function setWriteRes(text, color) {
    var out = $("writeRes");
    if (!out) return;
    out.textContent = text;
    out.style.color = color || "var(--muted)";
  }

  async function writeValue(nodeId) {
    var sel = $("dt");
    var inp = $("wv");
    var btn = $("writeBtn");
    if (!sel || !inp) return;
    var dt = sel.value;
    var raw = inp.value;
    var before = readValueText(nodeId);

    if (btn) { btn.disabled = true; btn.textContent = "写入中…"; }
    setWriteRes("写入中…", "var(--muted)");
    var res;
    try {
      res = unwrap(
        await invoke(
          "opcua/write",
          { id: state.connectionId, nodeId: nodeId, dataType: dt, value: raw },
          20000
        )
      ) || {};
    } catch (e) {
      setWriteRes("写入失败：" + msg(e), "var(--err)");
      toast("写入失败：" + msg(e), true);
      if (btn) { btn.disabled = false; btn.textContent = "写入"; }
      return;
    }

    if (res.success === false) {
      setWriteRes("写入失败：" + writeFailText(res), "var(--err)");
      toast("写入失败：" + writeFailText(res), true);
      if (btn) { btn.disabled = false; btn.textContent = "写入"; }
      return;
    }

    var usedType = res.dataType || dt;
    if (btn) { btn.disabled = false; btn.textContent = "写入"; }
    setWriteRes("写入成功 · 类型 " + usedType + " · 状态 " + (res.status || "Good"), "var(--ok)");
    toast("已写入 " + nodeId + " = " + raw);

    // Read back: "Good" plus an unchanged value means the point is read-only in practice
    // (simulated / computed / overwritten by the PLC program), which is worth saying out loud.
    await readValue(nodeId);
    var after = readValueText(nodeId);
    if (before !== null && after !== null && before === after) {
      setWriteRes(
        "写入被接受（" + (res.status || "Good") + "），但回读值仍是 " + after +
          "：该点位可能只读、由程序覆盖，或服务器忽略写入。",
        "var(--warn)"
      );
    }
  }

  // ----------------------------------------------------------------------
  // Drag & drop — points are dragged out of the tree into the middle board.
  // Pointer events only; see the note on `row.draggable` above for why.
  // ----------------------------------------------------------------------

  // Which pane is under the cursor — the board accepts points, the detail pane
  // only shows them. Hit-testing uses the pane rectangles rather than
  // elementFromPoint so an overlay (or the drag ghost) can never hide a target.
  function inRect(el, x, y) {
    if (!el) return false;
    var r = el.getBoundingClientRect();
    return x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
  }

  function dropTargetAt(x, y) {
    if (inRect(boardPane, x, y)) return "board";
    if (inRect(detailPane, x, y)) return "detail";
    return null;
  }

  function highlightDropTarget(target) {
    if (boardPane) boardPane.classList.toggle("drop-active", target === "board");
    if (detailPane) detailPane.classList.toggle("drop-active", target === "detail");
  }

  // Shared by both drag implementations: accept Variables, explain anything else.
  function dropNodeOnBoard(nodeId) {
    if (!nodeId) return;
    var node = state.nodes[nodeId] ? state.nodes[nodeId].data : null;
    if (node && node.nodeClass && node.nodeClass !== "Variable") {
      toast("只能拖入 Variable 点位（" + node.nodeClass + " 不可读取/写入）", true);
      return;
    }
    addWatch(node || { nodeId: nodeId, displayName: nodeId, nodeClass: "Variable" });
  }

  // Pointer-based drag: works even where the host webview swallows native DnD.
  var DRAG_THRESHOLD = 5;

  // Every Chromium/Edge webview has pointer events; the mouse fallback only
  // matters for hosts that do not, and the two never run at the same time.
  var HAS_POINTER = typeof window.PointerEvent === "function";
  var EV_DOWN = HAS_POINTER ? "pointerdown" : "mousedown";
  var EV_MOVE = HAS_POINTER ? "pointermove" : "mousemove";
  var EV_UP = HAS_POINTER ? "pointerup" : "mouseup";
  var EV_CANCEL = HAS_POINTER ? "pointercancel" : null;

  function startPointerDrag(ev, nodeId, row) {
    var startX = ev.clientX;
    var startY = ev.clientY;
    var ghost = null;
    var active = false;

    function onMove(e) {
      if (!active) {
        if (Math.abs(e.clientX - startX) + Math.abs(e.clientY - startY) < DRAG_THRESHOLD) return;
        active = true;
        document.body.classList.add("dnd-active");
        row.classList.add("drag-src");
        ghost = document.createElement("div");
        ghost.className = "drag-ghost";
        ghost.textContent = row.dataset.dragLabel || nodeId;
        document.body.appendChild(ghost);
      }
      ghost.style.left = e.clientX + 14 + "px";
      ghost.style.top = e.clientY + 12 + "px";
      highlightDropTarget(dropTargetAt(e.clientX, e.clientY));
    }

    function cleanup() {
      document.removeEventListener(EV_MOVE, onMove);
      document.removeEventListener(EV_UP, onUp);
      if (EV_CANCEL) document.removeEventListener(EV_CANCEL, onCancel);
      if (!active) return;
      active = false;
      document.body.classList.remove("dnd-active");
      row.classList.remove("drag-src");
      if (ghost && ghost.parentNode) ghost.parentNode.removeChild(ghost);
      highlightDropTarget(null);
    }

    function onUp(e) {
      var wasActive = active;
      cleanup();
      if (!wasActive) return;
      // The click event that follows the drag must not select/expand the row.
      state.suppressClick = true;
      setTimeout(function () { state.suppressClick = false; }, 300);

      var target = dropTargetAt(e.clientX, e.clientY);
      if (target === "board") dropNodeOnBoard(nodeId);
      else if (target === "detail") selectNode(nodeId);
    }

    function onCancel() { cleanup(); }

    document.addEventListener(EV_MOVE, onMove);
    document.addEventListener(EV_UP, onUp);
    if (EV_CANCEL) document.addEventListener(EV_CANCEL, onCancel);
  }

  // ----------------------------------------------------------------------
  // Resizable columns
  //
  // The three panes keep fixed pixel widths stored in localStorage; the two dividers
  // drag them, double-click resets, and the arrow keys nudge a focused divider.
  // ----------------------------------------------------------------------
  var COLS_KEY = "dbx-opcua-cols";
  var COLS_DEFAULT = { tree: 236, detail: 302 };
  var COL_MIN_TREE = 140;
  var COL_MIN_DETAIL = 190;
  var COL_MIN_BOARD = 200;

  // Width the two handles themselves take; the panes must leave room for them.
  function colsHandlesWidth() {
    var sum = 0;
    var l = $("splitLeft");
    var r = $("splitRight");
    if (l) sum += l.getBoundingClientRect().width;
    if (r) sum += r.getBoundingClientRect().width;
    return sum;
  }

  function colsClamp(treeW, detailW) {
    var total = layoutEl ? layoutEl.getBoundingClientRect().width : 0;
    if (!total) return { tree: treeW, detail: detailW };
    var avail = total - colsHandlesWidth();
    var maxTree = Math.max(COL_MIN_TREE, avail - detailW - COL_MIN_BOARD);
    var tree = Math.max(COL_MIN_TREE, Math.min(treeW, maxTree));
    var maxDetail = Math.max(COL_MIN_DETAIL, avail - tree - COL_MIN_BOARD);
    var detail = Math.max(COL_MIN_DETAIL, Math.min(detailW, maxDetail));
    return { tree: tree, detail: detail };
  }

  function colsApply(treeW, detailW) {
    if (!treePane || !detailPane) return;
    treePane.style.flex = "0 0 " + Math.round(treeW) + "px";
    detailPane.style.flex = "0 0 " + Math.round(detailW) + "px";
  }

  function colsCurrent() {
    return {
      tree: treePane ? treePane.getBoundingClientRect().width : COLS_DEFAULT.tree,
      detail: detailPane ? detailPane.getBoundingClientRect().width : COLS_DEFAULT.detail,
    };
  }

  function colsSave(treeW, detailW) {
    try {
      localStorage.setItem(
        COLS_KEY,
        JSON.stringify({ tree: Math.round(treeW), detail: Math.round(detailW) })
      );
    } catch (e) { /* private mode: widths just don't persist */ }
  }

  function colsLoad() {
    try {
      var raw = localStorage.getItem(COLS_KEY);
      var o = raw ? JSON.parse(raw) : null;
      if (o && typeof o.tree === "number" && typeof o.detail === "number") {
        return { tree: o.tree, detail: o.detail };
      }
    } catch (e) { /* ignore corrupt value */ }
    return COLS_DEFAULT;
  }

  function colsStartDrag(ev, handle, kind) {
    var startX = ev.clientX;
    var start = colsCurrent();
    handle.classList.add("dragging");
    document.body.classList.add("col-drag");
    try { handle.setPointerCapture(ev.pointerId); } catch (e) { /* older webview */ }

    function onMove(e) {
      var dx = e.clientX - startX;
      var next =
        kind === "tree"
          ? colsClamp(start.tree + dx, start.detail)
          : colsClamp(start.tree, start.detail - dx);
      colsApply(next.tree, next.detail);
    }
    function onEnd() {
      handle.classList.remove("dragging");
      document.body.classList.remove("col-drag");
      handle.removeEventListener("pointermove", onMove);
      handle.removeEventListener("pointerup", onEnd);
      handle.removeEventListener("pointercancel", onEnd);
      var cur = colsCurrent();
      colsSave(cur.tree, cur.detail);
    }
    handle.addEventListener("pointermove", onMove);
    handle.addEventListener("pointerup", onEnd);
    handle.addEventListener("pointercancel", onEnd);
  }

  function bindLayout() {
    if (!layoutEl || !treePane || !detailPane) return;

    var start = colsClamp(colsLoad().tree, colsLoad().detail);
    colsApply(start.tree, start.detail);

    [["splitLeft", "tree"], ["splitRight", "detail"]].forEach(function (pair) {
      var handle = $(pair[0]);
      var kind = pair[1];
      if (!handle) return;

      handle.addEventListener("pointerdown", function (ev) {
        if (ev.button !== 0) return;
        ev.preventDefault();
        colsStartDrag(ev, handle, kind);
      });

      handle.addEventListener("keydown", function (ev) {
        var step = ev.shiftKey ? 48 : 12;
        var delta = ev.key === "ArrowLeft" ? -step : ev.key === "ArrowRight" ? step : 0;
        if (!delta) return;
        ev.preventDefault();
        var cur = colsCurrent();
        var next =
          kind === "tree"
            ? colsClamp(cur.tree + delta, cur.detail)
            : colsClamp(cur.tree, cur.detail - delta);
        colsApply(next.tree, next.detail);
        colsSave(next.tree, next.detail);
      });

      handle.addEventListener("dblclick", function () {
        colsApply(COLS_DEFAULT.tree, COLS_DEFAULT.detail);
        try { localStorage.removeItem(COLS_KEY); } catch (e) { /* ignore */ }
      });
    });

    // A narrower host panel must not push the board out of view.
    window.addEventListener("resize", function () {
      var cur = colsCurrent();
      var next = colsClamp(cur.tree, cur.detail);
      colsApply(next.tree, next.detail);
    });
  }

  // ----------------------------------------------------------------------
  // Watch list
  // ----------------------------------------------------------------------
  function findItem(nodeId) {
    for (var i = 0; i < state.watch.length; i++) {
      if (state.watch[i].nodeId === nodeId) return state.watch[i];
    }
    return null;
  }

  function addWatch(node) {
    if (!node || !node.nodeId) return;
    if (node.nodeClass && node.nodeClass !== "Variable") {
      toast("只有 Variable 点位可以加入点位区", true);
      return;
    }
    if (findItem(node.nodeId)) { toast("该点位已在点位区中"); return; }
    state.watch.push({
      nodeId: node.nodeId,
      displayName: node.displayName || node.browseName || node.nodeId,
      browseName: node.browseName || "",
      dataType: "",
      value: null,
      status: "",
      sourceTimestamp: "",
    });
    saveWatch();
    renderWatch();
    syncWatchButtons();
    selectNode(node.nodeId); // dropping a point selects it: the detail pane follows
    if (state.polling) tick();
    toast("已加入点位区：" + (node.displayName || node.nodeId));
  }

  function removeWatch(nodeId) {
    state.watch = state.watch.filter(function (i) { return i.nodeId !== nodeId; });
    if (state.editingNodeId === nodeId) state.editingNodeId = "";
    saveWatch();
    renderWatch();
    syncWatchButtons();
    if (state.selected === nodeId) renderDetail(nodeId); // refresh the join/leave button
  }

  function syncWatchButtons() {
    Object.keys(state.nodes).forEach(function (nodeId) {
      var n = state.nodes[nodeId];
      var btn = n.li && n.li.querySelector(".watch-add");
      if (!btn) return;
      if (findItem(nodeId)) btn.classList.add("on");
      else btn.classList.remove("on");
    });
    var c = $("watchCount");
    if (c) c.textContent = String(state.watch.length);
  }

  function renderWatch() {
    watchList.innerHTML = "";
    state.watchEls = {};
    // Rebuilding closes every write row, so drop the "open editor" marker.
    state.editingNodeId = "";
    var count = $("watchCount");
    if (count) count.textContent = String(state.watch.length);

    // The empty state lives outside the list so it can double as the drop hint.
    dropHint.classList.toggle("hidden", state.watch.length > 0);
    if (!state.watch.length) { state.editingNodeId = ""; return; }

    state.watch.forEach(function (item) {
      var card = document.createElement("div");
      card.className = "watch-card" + (state.selected === item.nodeId ? " selected" : "");
      card.dataset.nodeId = item.nodeId;

      var row = document.createElement("div");
      row.className = "watch-item";
      row.dataset.nodeId = item.nodeId;
      // Clicking a card selects the point -> its details show in the right column.
      row.addEventListener("click", function () { selectNode(item.nodeId); });

      var main = document.createElement("div");
      main.className = "wi-main";
      var nm = document.createElement("div");
      nm.className = "wi-name";
      nm.textContent = item.displayName;
      nm.title = item.displayName;
      var id = document.createElement("div");
      id.className = "wi-id";
      id.textContent = item.nodeId;
      id.title = item.nodeId;
      main.appendChild(nm);
      main.appendChild(id);

      var valWrap = document.createElement("div");
      valWrap.className = "wi-val";

      var v = document.createElement("span");
      v.className = "wi-v stale";
      v.textContent = fmtValue(item.value);
      v.title = "点击就地改值，改完点「写入」下发";
      v.addEventListener("click", function (ev) { ev.stopPropagation(); beginEdit(item.nodeId); });

      var dt = document.createElement("span");
      dt.className = "wi-dt";
      dt.textContent = item.dataType || "";

      valWrap.appendChild(v);
      valWrap.appendChild(dt);

      var edit = document.createElement("button");
      edit.className = "wi-edit-btn";
      edit.textContent = "✎";
      edit.title = "就地改值并写入";
      edit.addEventListener("click", function (ev) { ev.stopPropagation(); beginEdit(item.nodeId); });

      var del = document.createElement("button");
      del.className = "wi-del";
      del.textContent = "×";
      del.title = "移除";
      del.addEventListener("click", function (ev) { ev.stopPropagation(); removeWatch(item.nodeId); });

      row.appendChild(main);
      row.appendChild(valWrap);
      row.appendChild(edit);
      row.appendChild(del);

      // Inline write row: opened on demand, and only the 写入 button sends it.
      var write = document.createElement("div");
      write.className = "wi-write hidden";

      var input = document.createElement("input");
      input.className = "wi-input";
      input.type = "text";
      input.placeholder = "写入值";
      input.spellcheck = false;

      var dtSel = document.createElement("select");
      dtSel.className = "wi-dt-sel";
      dtSel.innerHTML = dtypeOptions("");
      dtSel.title = "写入数据类型，默认按服务器类型";

      var wBtn = document.createElement("button");
      wBtn.className = "wi-btn";
      wBtn.textContent = "写入";

      var cBtn = document.createElement("button");
      cBtn.className = "wi-btn ghost";
      cBtn.textContent = "取消";

      var note = document.createElement("div");
      note.className = "wi-write-note";
      note.textContent = "点击「写入」才下发到设备；Esc 取消。";

      write.appendChild(input);
      write.appendChild(dtSel);
      write.appendChild(wBtn);
      write.appendChild(cBtn);
      write.appendChild(note);

      wBtn.addEventListener("click", function (ev) { ev.stopPropagation(); commitEdit(item.nodeId); });
      cBtn.addEventListener("click", function (ev) { ev.stopPropagation(); cancelEdit(item.nodeId); });
      input.addEventListener("keydown", function (e) {
        if (e.key === "Enter") { e.preventDefault(); commitEdit(item.nodeId); }
        else if (e.key === "Escape") { e.preventDefault(); cancelEdit(item.nodeId); }
      });
      // Clicking inside the write row must not re-select / collapse anything.
      write.addEventListener("click", function (ev) { ev.stopPropagation(); });

      card.appendChild(row);
      card.appendChild(write);
      watchList.appendChild(card);

      state.watchEls[item.nodeId] = {
        card: card, row: row, v: v, dt: dt,
        write: write, input: input, dtSel: dtSel, wBtn: wBtn, note: note,
      };
    });
  }

  // Repaint one board cell from the freshest data we have for that node.
  function paintItem(nodeId) {
    var el = state.watchEls[nodeId];
    // Never fight the user: an open write row keeps what they typed.
    if (!el || state.editingNodeId === nodeId) return;
    var item = findItem(nodeId);
    var last = state.lasts[nodeId] || {};
    var status = (item && item.status) || last.status || "";
    var ts = (item && item.sourceTimestamp) || last.sourceTimestamp || "";
    var name = (item && item.displayName) || nodeId;
    el.v.textContent = fmtValue(item ? item.value : last.value);
    el.v.classList.remove("stale");
    el.dt.textContent = (item && item.dataType) || last.dataType || "";
    el.v.title =
      name +
      (status ? " · 状态: " + status : "") +
      (ts ? " · 时间: " + ts : "") +
      "\n点击就地改值，改完点「写入」下发";
  }

  function applyValues(values) {
    values.forEach(function (r) {
      state.lasts[r.nodeId] = r;
      var item = findItem(r.nodeId);
      if (item) {
        item.value = r.value;
        item.dataType = r.dataType || item.dataType;
        item.status = r.status || "";
        item.sourceTimestamp = r.sourceTimestamp || "";
      }
      paintItem(r.nodeId);
    });
    if (state.selected) refreshValueBox(state.selected);
  }

  function flash(nodeId, ok) {
    var el = state.watchEls[nodeId];
    if (!el) return;
    el.v.classList.remove("flash-ok", "flash-err");
    el.v.classList.add(ok ? "flash-ok" : "flash-err");
    setTimeout(function () { el.v.classList.remove("flash-ok", "flash-err"); }, 700);
  }

  // Open the inline write row of a board card. Nothing is sent until the user
  // presses 写入 — losing focus no longer writes, which is what used to fire
  // accidental writes when a poll or a click stole focus mid-edit.
  function beginEdit(nodeId) {
    var item = findItem(nodeId);
    var el = state.watchEls[nodeId];
    if (!item || !el) return;
    if (state.editingNodeId && state.editingNodeId !== nodeId) cancelEdit(state.editingNodeId);
    if (state.editingNodeId === nodeId) { el.input.focus(); el.input.select(); return; }

    var current = item.value === null || item.value === undefined ? "" : String(item.value);
    el.input.value = current;
    var dt = item.dataType && WRITE_TYPES.indexOf(item.dataType) >= 0 ? item.dataType : "Auto";
    el.dtSel.value = dt;
    el.note.textContent = "点击「写入」才下发到设备；Esc 取消。";
    el.wBtn.disabled = false;
    el.wBtn.textContent = "写入";

    el.write.classList.remove("hidden");
    el.card.classList.add("editing");
    state.editingNodeId = nodeId;
    el.input.focus();
    el.input.select();
  }

  function cancelEdit(nodeId) {
    var el = state.watchEls[nodeId];
    if (state.editingNodeId === nodeId) state.editingNodeId = "";
    if (!el) return;
    el.write.classList.add("hidden");
    el.card.classList.remove("editing");
    el.wBtn.disabled = false;
    el.wBtn.textContent = "写入";
    paintItem(nodeId);
  }

  function commitEdit(nodeId) {
    var el = state.watchEls[nodeId];
    if (!el || state.editingNodeId !== nodeId) return;
    writeItem(nodeId, el.input.value, el.dtSel.value);
  }

  async function writeItem(nodeId, newVal, dataType) {
    var item = findItem(nodeId);
    var el = state.watchEls[nodeId];
    if (!item) return;
    var before = readValueText(nodeId);

    if (el) {
      el.wBtn.disabled = true;
      el.wBtn.textContent = "写入中…";
      el.note.textContent = "正在下发到设备…";
    }

    var res;
    try {
      res = unwrap(
        await invoke(
          "opcua/write",
          // "Auto" makes the backend read the node's DataType attribute. Sending a guessed
          // type here (the previous behaviour: last read type, or "String" when unknown)
          // is exactly what produced BadTypeMismatch on every numeric point.
          {
            id: state.connectionId,
            nodeId: nodeId,
            dataType: dataType || "Auto",
            value: newVal,
          },
          20000
        )
      ) || {};
    } catch (e) {
      flash(nodeId, false);
      toast("写入失败：" + msg(e), true);
      if (el) { // keep the row open so the value can be fixed and re-sent
        el.wBtn.disabled = false;
        el.wBtn.textContent = "写入";
        el.note.textContent = "写入失败：" + msg(e);
      }
      return;
    }

    if (res.success === false) {
      flash(nodeId, false);
      var why = writeFailText(res);
      toast("写入失败：" + why, true);
      if (el) {
        el.wBtn.disabled = false;
        el.wBtn.textContent = "写入";
        el.note.textContent = "写入失败：" + why;
      }
      return;
    }

    // Read back so the cell shows what the server actually accepted.
    try {
      var r = unwrap(
        await invoke("opcua/readMany", { id: state.connectionId, nodeIds: [nodeId] }, 10000)
      ) || {};
      applyValues(r.values || []);
    } catch (e) { /* non-fatal: the next poll refreshes it */ }

    var after = readValueText(nodeId);
    if (before !== null && after !== null && before === after) {
      flash(nodeId, false);
      toast(
        "写入被接受但值未变化：" + (item.displayName || nodeId) + " 可能只读或被程序覆盖",
        true
      );
      if (el) {
        el.wBtn.disabled = false;
        el.wBtn.textContent = "写入";
        el.note.textContent = "已下发，但回读值仍是 " + after + "：可能被程序覆盖或只读。";
      }
      return;
    }

    // Success: close the row, the refreshed value is already painted.
    state.editingNodeId = "";
    if (el) {
      el.write.classList.add("hidden");
      el.card.classList.remove("editing");
      el.wBtn.disabled = false;
      el.wBtn.textContent = "写入";
    }
    flash(nodeId, true);
    toast("已写入 " + (item.displayName || nodeId) + " = " + newVal);
  }

  // ----------------------------------------------------------------------
  // Polling
  // ----------------------------------------------------------------------
  function pollMs() {
    var v = parseInt($("pollMs").value, 10);
    return isNaN(v) ? 1000 : v;
  }

  function startPolling() {
    if (!state.watch.length) { toast("先添加监视点", true); return; }
    stopTimer();
    state.polling = true;
    var btn = $("pollBtn");
    btn.textContent = "⏸ 停止观察";
    btn.classList.add("running");
    state.timer = setInterval(tick, pollMs());
    tick();
  }

  function stopPolling() {
    stopTimer();
    state.polling = false;
    var btn = $("pollBtn");
    btn.textContent = "▶ 持续观察";
    btn.classList.remove("running");
  }

  function stopTimer() {
    if (state.timer) { clearInterval(state.timer); state.timer = null; }
  }

  async function tick() {
    if (!state.polling || !state.connectionId || !state.watch.length) return;
    if (state.tickBusy) return; // skip if the previous round is still in flight
    state.tickBusy = true;
    var epoch = state.deviceEpoch;
    try {
      var nodeIds = state.watch.map(function (i) { return i.nodeId; });
      var res = unwrap(
        await invoke("opcua/readMany", { id: state.connectionId, nodeIds: nodeIds }, 15000)
      );
      // Device switched while this read was in flight: its values belong to the
      // previous device, so drop them instead of repainting the board.
      if (epoch !== state.deviceEpoch) return;
      applyValues((res && res.values) || []);
      setStatus("观察中 · " + state.watch.length + " 点", "ok");
    } catch (e) {
      stopPolling();
      setStatus("轮询失败", "err");
      toast("轮询失败：" + msg(e) + "（若提示未连接，请先在 DBX 中打开该连接）", true);
    } finally {
      state.tickBusy = false;
    }
  }

  // ----------------------------------------------------------------------
  // Persistence (best effort — sandboxed storage may be unavailable)
  // ----------------------------------------------------------------------
  function saveWatch() {
    if (!state.connectionId) return;
    try {
      var slim = state.watch.map(function (i) {
        return { nodeId: i.nodeId, displayName: i.displayName, browseName: i.browseName };
      });
      localStorage.setItem(WATCH_KEY_PREFIX + state.connectionId, JSON.stringify(slim));
    } catch (e) { /* ignore */ }
  }

  function loadWatch(connId) {
    state.watch = [];
    try {
      var raw = localStorage.getItem(WATCH_KEY_PREFIX + connId);
      if (!raw) return;
      var arr = JSON.parse(raw);
      if (!Array.isArray(arr)) return;
      arr.forEach(function (i) {
        if (!i || !i.nodeId) return;
        if (findItem(i.nodeId)) return;
        state.watch.push({
          nodeId: i.nodeId,
          displayName: i.displayName || i.browseName || i.nodeId,
          browseName: i.browseName || "",
          dataType: "", value: null, status: "", sourceTimestamp: "",
        });
      });
    } catch (e) { /* ignore */ }
  }

  // ----------------------------------------------------------------------
  // Devices — the endpoint is configured here, not in the create form.
  //
  // A saved OPC UA connection is only a named workspace. The page picks a device
  // from the sidecar's registry and `device/connect` binds it to the current DBX
  // connection id, which is what every `opcua/*` call still carries.
  // ----------------------------------------------------------------------
  var devPanel = $("devPanel");

  function openDevPanel(open) {
    if (!devPanel) return;
    var on = open === undefined ? devPanel.classList.contains("hidden") : !!open;
    devPanel.classList.toggle("hidden", !on);
    var btn = $("devBtn");
    if (btn) btn.setAttribute("aria-expanded", on ? "true" : "false");
    if (!on) return;
    refreshDevices().then(function () {
      // Opening the panel with an empty form is the common first-run case: pick
      // the only device, or the one this workspace is already bound to.
      if ($("devHost").value.trim()) return;
      var target = deviceById(state.deviceActive) || (state.devices.length === 1 ? state.devices[0] : null);
      if (target) fillDeviceForm(target);
      else fillDeviceForm(null);
    });
    $("devHost").focus();
  }

  function deviceById(id) {
    if (!id) return null;
    for (var i = 0; i < state.devices.length; i++) {
      if (state.devices[i].id === id) return state.devices[i];
    }
    return null;
  }

  function newDeviceId() {
    return "dev-" + Date.now().toString(36);
  }

  function renderDevices() {
    var ul = $("devList");
    if (!ul) return;
    ul.innerHTML = "";
    if (!state.devices.length) {
      var empty = document.createElement("li");
      empty.className = "dev-empty";
      empty.textContent = "还没有设备：填好右侧表单后点「保存并连接」。";
      ul.appendChild(empty);
      return;
    }
    state.devices.forEach(function (d) {
      var busy = state.connectingId === d.id;
      var li = document.createElement("li");
      li.className = "dev-item" + (d.id === state.deviceId ? " selected" : "") +
        (busy ? " busy" : "");
      li.title = (d.name || d.id) + " · " + (d.host || "?") + ":" + d.port +
        "\n点击即切换并连接";
      // Keyboard reachable: the list is the primary way to switch devices now.
      li.setAttribute("role", "button");
      li.tabIndex = 0;

      var name = document.createElement("span");
      name.className = "dev-item-name";
      name.textContent = d.name || d.id;

      var addr = document.createElement("span");
      addr.className = "dev-item-addr";
      addr.textContent = (d.host || "(未填主机)") + ":" + d.port;

      var st = document.createElement("span");
      var live = !!(d.active || d.connected);
      st.className = "dev-item-state " + (busy ? "busy" : (live ? "on" : "off"));
      st.textContent = busy
        ? "◌ 连接中…"
        : (d.active ? "● 已连接（当前）" : (live ? "● 已连接" : "○ 未连接 · 点击切换"));

      li.appendChild(name);
      li.appendChild(addr);
      li.appendChild(st);
      li.addEventListener("click", function () { selectDevice(d); });
      li.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter" || ev.key === " ") { ev.preventDefault(); selectDevice(d); }
      });
      ul.appendChild(li);
    });
  }

  /// True when the form holds edits the user has not saved yet. Empty password
  /// means "keep the stored one", so only a typed password counts as an edit.
  function isFormDirtyFor(dev) {
    if (!dev) return false;
    if ($("devName").value.trim() !== (dev.name || "")) return true;
    if ($("devHost").value.trim() !== (dev.host || "")) return true;
    if ((parseInt($("devPort").value, 10) || 4840) !== (dev.port || 4840)) return true;
    if ($("devUser").value.trim() !== (dev.username || "")) return true;
    if ($("devPass").value) return true;
    return $("devTrust").checked !== !!(dev.trustInsecure);
  }

  /// Clicking a device in the list switches to it directly — no need to press
  /// 保存并连接, which now only persists edits.
  async function selectDevice(dev) {
    if (!dev) return;
    if (state.connectingId) {
      var ongoing = deviceById(state.connectingId);
      toast("正在连接 " + (ongoing ? (ongoing.name || ongoing.id) : "设备") + "，请稍候", true);
      return;
    }
    // Unsaved edits belong to the device currently in the form.
    var current = deviceById(state.deviceId);
    if (current && current.id !== dev.id && isFormDirtyFor(current)) {
      var discard = await askConfirm(
        "丢弃未保存的修改？",
        "「" + (current.name || current.id) + "」的修改还没保存，切换到「" +
          (dev.name || dev.id) + "」会丢弃这些修改。",
        "丢弃并切换",
        true
      );
      if (!discard) return;
    }
    fillDeviceForm(dev);
    var label = dev.name || dev.id;
    if (!dev.host) {
      toast("「" + label + "」还没填主机：补全后点「保存并连接」", true);
      $("devHost").focus();
      return;
    }
    if (dev.id === state.deviceActive) {
      setStatus("已连接", "ok");
      toast("已切换到 " + label);
      return;
    }
    var ok = await connectDevice(dev.id);
    // Re-sync the form from the registry so the saved-password hint and the
    // selected marker match what the sidecar now reports.
    if (ok) fillDeviceForm(deviceById(dev.id));
  }

  function fillDeviceForm(dev) {
    state.deviceId = dev ? dev.id : "";
    $("devName").value = dev ? (dev.name || "") : "";
    $("devHost").value = dev ? (dev.host || "") : "";
    $("devPort").value = dev ? (dev.port || 4840) : 4840;
    $("devUser").value = dev ? (dev.username || "") : "";
    $("devPass").value = "";
    $("devTrust").checked = !!(dev && dev.trustInsecure);
    $("devDelete").disabled = !dev;
    $("devDisconnect").disabled = !dev;
    $("devHint").textContent = !dev
      ? "密码只存在内存中（不落盘）；主机、端口等非敏感字段保存在本机配置目录。"
      : (dev.hasPassword
          ? "本次运行已设置密码（只存在内存中，重启后需重填）；留空则不修改。"
          : (dev.username
              ? "本次运行没有可用密码：设备用用户名认证，改过主机/端口/用户名后原密码会被清除，请重新输入。"
              : "密码只保存在内存中，不会写入磁盘；留空表示匿名。"));
    renderDevices();
  }

  function readDeviceForm() {
    var host = $("devHost").value.trim();
    if (!host) { toast("请填写 OPC UA 主机（IP 或域名）", true); $("devHost").focus(); return null; }
    var port = parseInt($("devPort").value, 10);
    if (!port || port < 1 || port > 65535) port = 4840;
    return {
      id: state.deviceId || newDeviceId(),
      name: $("devName").value.trim() || host,
      host: host,
      port: port,
      username: $("devUser").value.trim(),
      password: $("devPass").value,
      trust_insecure: $("devTrust").checked,
    };
  }

  async function refreshDevices() {
    if (!state.connectionId) { state.devices = []; state.deviceActive = ""; renderDevices(); return state.devices; }
    try {
      var res = unwrap(await invoke("device/list", { connectionId: state.connectionId })) || {};
      state.devices = Array.isArray(res.devices) ? res.devices : [];
      state.deviceActive = res.active || "";
      if (!state.deviceId && state.deviceActive) state.deviceId = state.deviceActive;
    } catch (e) {
      state.devices = [];
      state.deviceActive = "";
    }
    renderDevices();
    return state.devices;
  }

  function showTreeHint() {
    var el = $("treeHint");
    if (!el) return;
    if (state.deviceActive) { hideTreeHint(); return; }
    el.innerHTML = state.devices.length
      ? "已保存 <b>" + state.devices.length + "</b> 台设备，但尚未连接。<br>点右上角 <b>「设备」</b>，<b>点一下设备名</b>即可切换并连接。"
      : "尚未配置 OPC UA 端点。<br>点右上角 <b>「设备」</b>，填写主机与端口后点「保存并连接」。";
    el.classList.remove("hidden");
  }

  function hideTreeHint() {
    var el = $("treeHint");
    if (el) el.classList.add("hidden");
  }

  async function connectDevice(id) {
    if (!id) return false;
    if (!state.connectionId) {
      toast("当前没有打开的 OPC UA 工作区：请从 DBX 连接列表打开一个", true);
      return false;
    }
    state.connectingId = id;
    renderDevices();
    setStatus("连接中…", "ok");
    try {
      var res = unwrap(
        await invoke("device/connect", { id: id, connectionId: state.connectionId }, 90000)
      ) || {};
      await refreshDevices();
      if (res.connected) {
        setStatus("已连接", "ok");
        hideTreeHint();
        await loadRoots();
        // The board still holds values read from the previous device; showing
        // them under a new device would be a lie. Bump the epoch so a read that
        // is still in flight for the old device cannot paint over the new one,
        // then let the poller (if running) refill immediately.
        state.deviceEpoch++;
        state.lasts = {};
        state.selected = "";
        state.editingNodeId = "";
        detail.innerHTML = '<p class="hint">已切换设备。在左侧树或中间点位区选择一个点位查看详情。</p>';
        renderWatch();
        if (state.polling) tick(); else readWatchOnce();
        toast("已连接 " + (res.endpoint || id));
        return true;
      }
      setStatus("未连接", "err");
      showTreeHint();
      toast("连接失败：" + (res.message || "服务器无响应"), true);
      return false;
    } catch (e) {
      setStatus("连接失败", "err");
      showTreeHint();
      toast("连接失败：" + msg(e), true);
      return false;
    } finally {
      state.connectingId = "";
      renderDevices();
    }
  }

  async function saveAndConnect() {
    var form = readDeviceForm();
    if (!form) return;
    var exists = !!deviceById(form.id);
    var payload = {
      id: form.id,
      name: form.name,
      host: form.host,
      port: form.port,
      username: form.username,
      trust_insecure: form.trust_insecure,
    };
    // An empty password box means "keep the stored password"; sending "" would
    // deliberately clear it.
    if (form.password) payload.password = form.password;
    var saved = null;
    try {
      saved = unwrap(await invoke(exists ? "device/configure" : "device/add", payload)) || {};
    } catch (e) {
      toast("保存失败：" + msg(e), true);
      return;
    }
    state.deviceId = form.id;
    $("devPass").value = "";
    await refreshDevices();
    // Changing the host/port/username clears the in-memory password: carrying it
    // to a new endpoint is exactly how a credential would end up at the wrong PLC.
    // Stop here and ask for it again instead of dialling without one.
    if (saved && saved.passwordCleared) {
      fillDeviceForm(deviceById(form.id));
      setStatus("需要密码", "err");
      toast(saved.message || "连接目标已变更，请重新输入密码后再连接", true);
      $("devPass").focus();
      return;
    }
    await connectDevice(form.id);
    fillDeviceForm(deviceById(form.id));
  }

  async function disconnectDevice() {
    if (!state.deviceId) return;
    try {
      await invoke("device/disconnect", { id: state.deviceId, connectionId: state.connectionId });
      state.deviceActive = "";
      tree.innerHTML = "";
      setStatus("未连接");
      await refreshDevices();
      showTreeHint();
      toast("已断开");
    } catch (e) {
      toast("断开失败：" + msg(e), true);
    }
  }

  async function deleteDevice() {
    if (!state.deviceId) return;
    var dev = deviceById(state.deviceId);
    var label = dev ? (dev.name || dev.id) : state.deviceId;
    var okDelete = await askConfirm(
      "删除设备",
      "确定删除「" + label + "」？只移除本机保存的配置与当前会话，不影响服务器。",
      "删除",
      true
    );
    if (!okDelete) return;
    try {
      await invoke("device/remove", { id: state.deviceId });
      state.deviceId = "";
      state.deviceActive = "";
      tree.innerHTML = "";
      setStatus("未连接");
      await refreshDevices();
      fillDeviceForm(state.devices.length === 1 ? state.devices[0] : null);
      showTreeHint();
      toast("设备已删除");
    } catch (e) {
      toast("删除失败：" + msg(e), true);
    }
  }

  // ----------------------------------------------------------------------
  // Bootstrap — start only after `dbxPlugin.ready` resolves.
  // ----------------------------------------------------------------------
  async function boot() {
    if (!window.dbxPlugin) {
      setStatus("未在 DBX 宿主中运行", "err");
      return;
    }
    await window.dbxPlugin.ready;

    bindLayout(); // column widths; dragging points needs no board listener —
                  // the pointer drag hit-tests the pane rectangles itself.

    // Device panel: host/port/credentials are edited here instead of in the
    // connection form, so opening it is the normal first step.
    $("devBtn").addEventListener("click", function (ev) {
      ev.stopPropagation();
      openDevPanel();
    });
    $("devNew").addEventListener("click", function () { fillDeviceForm(null); $("devHost").focus(); });
    $("devSave").addEventListener("click", saveAndConnect);
    $("devDisconnect").addEventListener("click", disconnectDevice);
    $("devDelete").addEventListener("click", deleteDevice);
    $("devForm").addEventListener("keydown", function (ev) {
      if (ev.key === "Enter") { ev.preventDefault(); saveAndConnect(); }
    });

    document.addEventListener("click", function (ev) {
      if (!devPanel || devPanel.classList.contains("hidden")) return;
      if (devPanel.contains(ev.target) || ev.target === $("devBtn")) return;
      openDevPanel(false);
    });
    document.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape") openDevPanel(false);
    });
    $("pollBtn").addEventListener("click", function () {
      if (state.polling) stopPolling(); else startPolling();
    });
    $("pollMs").addEventListener("change", function () {
      if (state.polling) startPolling();
    });
    $("clearWatch").addEventListener("click", function () {
      if (!state.watch.length) return;
      state.watch = [];
      state.editingNodeId = "";
      saveWatch();
      renderWatch();
      syncWatchButtons();
    });

    var conns = await loadConnections();
    state.connections = conns;

    // Prefer the workbench context's connectionId — the host opens this workbench
    // for a specific connection, so it is authoritative.
    var ctx = window.dbxPlugin.context || {};
    var ctxId = ctx.connectionId || null;
    var opcua = conns.filter(connMatches);

    if (ctxId) {
      await useConnection(ctxId);
    } else if (opcua.length) {
      await useConnection(opcua[0].id);
    } else {
      // Never fall back to an unrelated connection (that is how a Modbus device
      // used to show up here).
      setConnLabel("未选择工作区", "");
      setStatus("未发现 OPC UA 连接", "err");
      toast("未发现 OPC UA 连接：先新建一个 OPC UA 连接（只需填名称），端点在工作台里配置", true);
    }

    if (typeof window.dbxPlugin.onContext === "function") {
      window.dbxPlugin.onContext(function (next) {
        var id = next && next.connectionId;
        if (id && id !== state.connectionId) useConnection(id);
      });
    }
  }

  window.addEventListener("DOMContentLoaded", function () {
    boot().catch(function (e) {
      setStatus("初始化失败", "err");
      toast("初始化失败：" + msg(e), true);
    });
  });
})();
