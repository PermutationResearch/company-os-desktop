//! Static browser handoff: no callback values, scripts, fonts, or remote assets.
//! Company OS is the sole visible brand. The supplied artwork is embedded unchanged.
//! A validated code is an approval receipt, not confirmation of account saving.

use base64::Engine as _;

pub(super) enum CallbackOutcome {
    ApprovalReceived,
    ProviderError,
    Invalid,
}

pub(super) fn render(outcome: CallbackOutcome) -> (&'static str, String) {
    let (status, tone, title, description, next_step, detail) = match outcome {
        CallbackOutcome::ApprovalReceived => (
            "200 OK",
            "received",
            "Approval received.",
            "Your browser step is complete. Company OS still needs to finish saving your account.",
            "Return to the Company OS desktop app",
            "Check your connection status in Connectors. The app will confirm when your sign-in is saved.",
        ),
        CallbackOutcome::ProviderError => (
            "200 OK",
            "incomplete",
            "Sign-in wasn’t completed.",
            "The service did not complete this sign-in. No account connection has been confirmed.",
            "Return to Company OS",
            "Open Connectors to review the status. Choose Connect again when you’re ready to retry.",
        ),
        CallbackOutcome::Invalid => (
            "400 Bad Request",
            "invalid",
            "This sign-in could not be verified.",
            "This browser response could not be matched to your sign-in attempt.",
            "Start again from Company OS",
            "Return to Connectors in the desktop app and start a new sign-in. This page cannot finish the connection.",
        ),
    };
    // Every substitution is fixed local content. OAuth state, code, provider
    // error text, and the request URL never enter the browser document.
    let grain = base64::engine::general_purpose::STANDARD
        .encode(include_bytes!("connector_callback_grain.svg"));
    let artwork = base64::engine::general_purpose::STANDARD
        .encode(include_bytes!("connector_callback_art.png"));
    let body = HTML
        .replace("{{ARTWORK}}", &artwork)
        .replace("{{GRAIN}}", &grain)
        .replace("{{TONE}}", tone)
        .replace("{{TITLE}}", title)
        .replace("{{DESCRIPTION}}", description)
        .replace("{{NEXT_STEP}}", next_step)
        .replace("{{DETAIL}}", detail);
    (status, body)
}

const HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="color-scheme" content="dark">
  <meta name="referrer" content="no-referrer">
  <title>{{TITLE}} — Company OS</title>
  <style>
    :root {
      color-scheme: dark;
      --ink: #f3eefb;
      --muted: #c6bbd8;
      --line: rgba(204, 183, 247, .19);
      --accent: #c6a8ff;
      --error: #efb5c8;
      --grain: url("data:image/svg+xml;base64,{{GRAIN}}");
    }
    * { box-sizing: border-box; }
    html { min-height: 100%; background: #191126; }
    body {
      position: relative;
      margin: 0;
      min-height: 100vh;
      min-height: 100svh;
      padding: clamp(24px, 5vh, 52px) clamp(20px, 4vw, 64px);
      isolation: isolate;
      background:
        radial-gradient(ellipse at 9% 1%, #8970b0 0, transparent 48%),
        radial-gradient(ellipse at 103% 19%, #735098 0, transparent 52%),
        linear-gradient(165deg, #50386f 0%, #302047 55%, #100d19 100%);
      color: var(--ink);
      font-family: "Avenir Next", Avenir, "Segoe UI", sans-serif;
      -webkit-font-smoothing: antialiased;
    }
    body::before {
      content: "";
      position: absolute;
      inset: 0;
      z-index: -1;
      pointer-events: none;
      background-image: var(--grain);
      background-size: 180px 180px;
      opacity: .3;
      mix-blend-mode: overlay;
    }
    .page {
      position: relative;
      width: min(100%, 1040px);
      margin-inline: auto;
      padding: 11px;
      border: 1px solid #57505f;
      border-radius: 21px;
      background: #181720;
      box-shadow: 0 18px 60px rgba(4, 2, 10, .45), inset 0 0 0 1px rgba(222, 210, 245, .05);
    }
    .canvas {
      position: relative;
      overflow: hidden;
      isolation: isolate;
      border: 1px solid #38313f;
      border-radius: 12px;
      background: #08080d;
    }
    .artwork {
      position: absolute;
      inset: 0;
      z-index: -2;
      pointer-events: none;
      display: block;
      width: 100%;
      height: 100%;
      object-fit: cover;
      object-position: right center;
    }
    .canvas::after {
      content: "";
      position: absolute;
      inset: 0;
      z-index: -1;
      pointer-events: none;
      background:
        linear-gradient(90deg, rgba(7,7,12,.91) 0, rgba(7,7,12,.77) 44%, rgba(7,7,12,.12) 100%),
        linear-gradient(0deg, #07070b 2%, rgba(7,7,11,.9) 20%, transparent 90%);
    }
    .brand {
      display: flex;
      align-items: center;
      padding: 30px 42px 22px;
    }
    .wordmark {
      font-size: 28px;
      line-height: 1;
      font-weight: 700;
      letter-spacing: -1.4px;
    }
    main {
      max-width: 690px;
      padding: 34px 42px 38px;
    }
    .eyebrow {
      display: flex;
      align-items: center;
      gap: 10px;
      margin: 0 0 22px;
      color: var(--accent);
      font-size: 11px;
      line-height: 1.6;
      font-weight: 650;
      letter-spacing: .13em;
      text-transform: uppercase;
    }
    .signal {
      width: 6px;
      height: 6px;
      flex: none;
      border-radius: 50%;
      background: currentColor;
    }
    .incomplete .eyebrow, .invalid .eyebrow { color: var(--error); }
    h1 {
      margin: 0;
      font-size: clamp(34px, 4.5vw, 52px);
      line-height: 1.12;
      font-weight: 550;
      letter-spacing: -.04em;
      text-wrap: balance;
      overflow-wrap: anywhere;
    }
    .description {
      max-width: 465px;
      margin: 21px 0 0;
      color: var(--muted);
      font-size: 16px;
      line-height: 1.75;
    }
    .next-step {
      display: grid;
      grid-template-columns: 25px 1fr;
      gap: 12px;
      margin-top: 36px;
      padding-top: 22px;
      border-top: 1px solid var(--line);
    }
    .arrow { color: var(--accent); font-size: 24px; line-height: 1.15; }
    h2 {
      margin: 0;
      font-size: 15px;
      line-height: 1.5;
      font-weight: 600;
      letter-spacing: -.01em;
    }
    .detail {
      max-width: 450px;
      margin: 8px 0 0;
      color: var(--muted);
      font-size: 13px;
      line-height: 1.75;
    }
    footer {
      padding: 18px 42px 22px;
      border-top: 1px solid var(--line);
      color: var(--muted);
      font-size: 12px;
      line-height: 1.6;
    }
    @media (max-width: 540px) {
      body { padding: 18px 14px; }
      .page { padding: 7px; border-radius: 17px; }
      .canvas { border-radius: 10px; }
      .brand { padding: 25px 23px 17px; }
      .wordmark { font-size: 26px; }
      main { padding: 25px 23px 30px; }
      .description { font-size: 15px; }
      .next-step { margin-top: 29px; }
      footer { padding: 17px 23px 20px; }
      .canvas::after { background: linear-gradient(180deg, rgba(7,7,12,.74), #07070b 90%); }
    }
    @media (forced-colors: active) {
      .artwork, body::before, .canvas::after { display: none; }
      .page, .canvas { border-color: CanvasText; }
      .signal { background: CanvasText; }
    }
  </style>
</head>
<body class="{{TONE}}">
  <div class="page">
    <div class="canvas">
      <img class="artwork" alt="" aria-hidden="true" src="data:image/png;base64,{{ARTWORK}}">
      <header class="brand" aria-label="Company OS">
        <span class="wordmark">Company OS</span>
      </header>
      <main aria-labelledby="page-title">
        <p class="eyebrow"><span class="signal" aria-hidden="true"></span>Account sign-in</p>
        <h1 id="page-title">{{TITLE}}</h1>
        <p class="description">{{DESCRIPTION}}</p>
        <section class="next-step" aria-labelledby="next-step-title">
          <span class="arrow" aria-hidden="true">↗</span>
          <div>
            <h2 id="next-step-title">{{NEXT_STEP}}</h2>
            <p class="detail">{{DETAIL}}</p>
          </div>
        </section>
      </main>
      <footer>You can close this tab.</footer>
    </div>
  </div>
</body>
</html>"#;
