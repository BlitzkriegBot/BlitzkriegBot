---
layout: home
title: BlitzkriegBot
description: 学会像文艺复兴一样交易 —— 不是又一个量化框架，而是属于独立交易者的 TradingOS。
pageClass: bb-renaissance-home

hero:
  name: BlitzkriegBot
  text: 学会像文艺复兴一样交易。
  tagline: 不是又一个量化框架，而是属于独立交易者的 TradingOS。摒弃预测，拥抱概率。用微内核与极速执行，挖掘市场的微观 Alpha。
  actions:
    - theme: brand
      text: 查看架构蓝图
      link: /architecture
    - theme: alt
      text: 快速启动
      link: /getting-started

features:
  - title: 像文艺复兴一样交易
    details: 摒弃 K 线预测与指标幻想。以海量微观结构数据、高胜率统计异常与硬性 +EV 数学地板，从市场混乱中提取确定性。
    link: /renaissance-philosophy
    linkText: 阅读交易哲学
  - title: TradingOS 微内核架构
    details: ome-song Rust 零策略微内核、stone 同源回测、PonyYiDan UI 与 StoreApi SQLite 事务。多账户物理隔离，策略永不直连交易所。
    link: /architecture
    linkText: 查看架构蓝图
  - title: 影子进化引擎 2.0
    details: 出厂默认开启。基于本机真实 RTT 延迟的孪生撮合、+50ms 至 +5s 反事实轨迹与 UCB1 多臂老虎机，利用闲置算力 24 小时自我进化。
    link: /shadow-evolution
    linkText: 探索进化引擎
  - title: 市场状态感知器
    details: 实时捕获现货 1m 闪崩与盘口买盘深度抽干。恐慌市自动物理静默动量开仓，平稳市按需路由策略，绝不干涉既有平仓与止损。
    link: /regime-detector
    linkText: 了解状态机
---

<section class="ren-band ren-manifesto">
  <blockquote class="ren-quote">
    “我们不预测未来，我们只从混乱中提取数学的确定性。”
  </blockquote>
  <p class="ren-quote-meta">The Renaissance Philosophy · 统计套利、微观订单流与零情绪执行</p>
</section>

<section class="ren-band">
  <div class="ren-section-head">
    <h2>核心工程指标</h2>
    <p>所有数字来自真实代码与运行契约，拒绝虚标。</p>
  </div>
  <div class="ren-metrics">
    <div class="ren-metric">
      <div class="ren-metric-val">100%</div>
      <div class="ren-metric-label">Rust 热路径微内核</div>
      <div class="ren-metric-sub">无 GC 停顿 · ArcSwap 零锁读参</div>
    </div>
    <div class="ren-metric">
      <div class="ren-metric-val">4</div>
      <div class="ren-metric-label">道不可绕过物理安全锁</div>
      <div class="ren-metric-sub">声明锁 / 值域锁 / 梯度锁 / 物理法则锁</div>
    </div>
    <div class="ren-metric">
      <div class="ren-metric-val">≤ 10%</div>
      <div class="ren-metric-label">影子引擎 CPU 预算上限</div>
      <div class="ren-metric-sub">适配 2H2G 低配 VPS · 绝不抢占撮合热路径</div>
    </div>
    <div class="ren-metric">
      <div class="ren-metric-val">4</div>
      <div class="ren-metric-label">已接入市场插件</div>
      <div class="ren-metric-sub">Polymarket · Kalshi · PredictFun · PolySimulator</div>
    </div>
  </div>
  <div class="ren-repo-strip">
    <RepoStat kind="commits" label="主线提交（Commits）" />
    <RepoStat kind="pullRequests" label="已合并（Pull Requests）" />
  </div>
</section>

<section class="ren-band">
  <div class="ren-section-head">
    <h2>三条主轴，同一颗内核</h2>
    <p>不是三套割裂的脚本拼装，dry、回测与实盘共享同一本账与同一道风控闸门。</p>
  </div>
  <div class="ren-grid-3">
    <article class="ren-card">
      <div class="ren-card-kicker">ome-song</div>
      <h3>零策略 Rust 微内核</h3>
      <p>出厂不内置写死策略。核心锁保护决策与下单的原子节拍，多账户账本物理隔离，凭据永不过线。</p>
    </article>
    <article class="ren-card">
      <div class="ren-card-kicker">stone</div>
      <h3>实盘同源回测引擎</h3>
      <p>加载实盘同一份策略包与真实费率模型，强制注入 250ms+ 网络延迟与吃单深度衰减，剔除伪 Alpha。</p>
    </article>
    <article class="ren-card">
      <div class="ren-card-kicker">PonyYiDan</div>
      <h3>控制面板与终端</h3>
      <p>Vue 3 WebUI 与纯 Rust TUI 通过 Unix Domain Socket 读取同一份内核快照，实时监控 Regime 与影子榜。</p>
    </article>
  </div>
</section>

<section class="ren-band">
  <div class="ren-section-head">
    <h2>实机运行界面</h2>
    <p>全部来自真实运行的 PonyYiDan 面板，不是概念渲染图。</p>
  </div>
  <div class="ren-shots">
    <figure class="ren-shot ren-shot-wide">
      <img src="./screenshots/panel-blueprint.png" alt="BlitzkriegBot Blueprint 策略画布运行视图" loading="lazy" />
      <figcaption>Blueprint 策略画布 · 可视化编译并下发至沙箱</figcaption>
    </figure>
    <figure class="ren-shot">
      <img src="./screenshots/panel-markets.png" alt="事件市场 BTC UP/DOWN 盘口视图" loading="lazy" />
      <figcaption>订单流盘口 · BTC 5m / 15m 实时深度</figcaption>
    </figure>
    <figure class="ren-shot">
      <img src="./screenshots/panel-strategies.png" alt="策略管理与自动路由面板" loading="lazy" />
      <figcaption>策略治理 · 影子进化与市场状态路由</figcaption>
    </figure>
  </div>
</section>

<section class="ren-band ren-cta-band">
  <div class="ren-cta-box">
    <div>
      <h2>从第一条命令开始</h2>
      <p>默认以 <code>DRY_RUN=true</code> 安全启动，不触碰真实资金，先在真实盘口流中观测影子引擎的自我进化。</p>
    </div>
    <pre class="ren-cmd"><code>cargo build --release
blitzkrieg run --enable-strategy late_favorite</code></pre>
  </div>
</section>
