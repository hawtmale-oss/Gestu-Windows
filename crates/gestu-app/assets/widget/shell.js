(function(){
  var f = document.getElementById('w');
  var name = __BRIDGE__, token = __TOKEN__, maxH = __MAXH__, maxP = __MAXP__;
  var host = window[name];
  function send(o){ try { if (host) host.post(token, JSON.stringify(o)); } catch (e) {} }
  var lastPromptAt = 0;
  var PROMPT_COOLDOWN_MS = 800;
  window.addEventListener('message', function(e){
    if (e.source !== f.contentWindow) return;
    var d = e.data;
    if (!d || typeof d !== 'object' || d.gestu !== 1) return;
    if (d.t === 'h') {
      var h = Math.max(0, Math.min(maxH, Math.round(Number(d.v) || 0)));
      if (h > 0) {
        f.style.height = h + 'px';
        send({ t: 'h', v: h });
      }
    } else if (d.t === 'p') {
      var now = Date.now();
      var hasActivation = d.u === 1 || !!(navigator.userActivation && navigator.userActivation.isActive);
      if (!hasActivation || (now - lastPromptAt) < PROMPT_COOLDOWN_MS) return;
      var text = String(d.v == null ? '' : d.v).slice(0, maxP);
      if (text.trim()) { lastPromptAt = now; send({ t: 'p', v: text }); }
    } else if (d.t === 'g') {
      send({ t: 'g', v: d.v ? 1 : 0 });
    } else if (d.t === 'f') {
      send({ t: 'f', v: d.v ? 1 : 0 });
    } else if (d.t === 'e') {
      send({ t: 'e', v: String(d.v == null ? '' : d.v).slice(0, 300) });
    } else if (d.t === 'w') {
      var dy = Number(d.v) || 0;
      if (dy !== 0) send({ t: 'w', v: dy });
    }
  });
  f.srcdoc = __WIDGET__;
})();
