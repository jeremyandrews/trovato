/**
 * Chat widget — SSE streaming chat with the AI chatbot.
 *
 * Initializes on any element with class "chat-widget". Reads configuration
 * from data attributes:
 *   data-machine-name: widget identifier for DOM element IDs
 *
 * Requests go through Trovato.fetch, which sends the page's CSRF token and
 * takes the next one from each answer, so every message, not only the first,
 * is accepted.
 */
(function () {
  'use strict';

  var tr = function (source, args) {
    return window.trovatoText ? window.trovatoText(source, args) : String(source).replace(/\{([a-z_]+)\}/g, function (m, k) { return args && Object.prototype.hasOwnProperty.call(args, k) ? String(args[k]) : m; });
  };

  function initWidget(widget) {
    var wid = widget.getAttribute('data-machine-name');
    if (!wid) return;

    var form = document.getElementById('chat-form-' + wid);
    var input = document.getElementById('chat-input-' + wid);
    var messages = document.getElementById('chat-messages-' + wid);
    if (!form || !input || !messages) return;

    if (!Trovato.csrfToken()) {
      var notice = document.createElement('p');
      notice.className = 'chat-login-notice';
      notice.textContent = tr('Please log in to use the chat.');
      form.style.display = 'none';
      messages.parentNode.insertBefore(notice, messages);
      return;
    }

    function formatChat(text) {
      // Basic markdown: **bold**, numbered lists, line breaks
      var safe = text
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;');
      safe = safe.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
      safe = safe.replace(/\n(\d+)\.\s/g, '<br>$1. ');
      safe = safe.replace(/\n- /g, '<br>&bull; ');
      safe = safe.replace(/\n\n/g, '<br><br>');
      safe = safe.replace(/\n/g, '<br>');
      return safe;
    }

    function appendMsg(role, text) {
      var div = document.createElement('div');
      div.className = 'chat-message chat-message--' + role;
      if (role === 'assistant') {
        div.innerHTML = formatChat(text);
      } else {
        div.textContent = text;
      }
      messages.appendChild(div);
      messages.scrollTop = messages.scrollHeight;
      return div;
    }

    // One question at a time: the server stores an answer when its stream
    // ends, and a question sent before then would be answered without it and
    // overwrite it in the session.
    var button = form.querySelector('button[type="submit"]');
    var busy = false;
    function setBusy(on) {
      busy = on;
      input.disabled = on;
      if (button) button.disabled = on;
    }

    form.addEventListener('submit', async function (e) {
      e.preventDefault();
      if (busy) return;
      var text = input.value.trim();
      if (!text) return;
      input.value = '';
      appendMsg('user', text);
      setBusy(true);

      var assistantDiv = appendMsg('assistant', '');
      var assistantText = '';

      try {
        var response = await Trovato.fetch('/api/v1/chat', {
          method: 'POST',
          // The page's negotiated language, so a reply can follow it.
          json: { message: text, language: document.documentElement.lang || undefined }
        });

        var reader = response.body.getReader();
        var decoder = new TextDecoder();
        var buffer = '';

        while (true) {
          var result = await reader.read();
          if (result.done) break;
          buffer += decoder.decode(result.value, { stream: true });
          var lines = buffer.split('\n');
          buffer = lines.pop() || '';
          for (var i = 0; i < lines.length; i++) {
            var line = lines[i].trim();
            if (line.startsWith('data: ')) {
              try {
                var data = JSON.parse(line.substring(6));
                if (data.type === 'token') {
                  assistantText += data.text;
                  assistantDiv.innerHTML = formatChat(assistantText);
                  messages.scrollTop = messages.scrollHeight;
                } else if (data.type === 'error') {
                  assistantDiv.textContent = tr('Error: {message}', { message: data.message });
                  assistantDiv.classList.add('chat-message--error');
                }
              } catch (parseErr) {
                // Ignore malformed SSE lines
              }
            }
          }
        }
      } catch (fetchErr) {
        assistantDiv.textContent = tr('Error: {message}', { message: fetchErr.message });
        assistantDiv.classList.add('chat-message--error');
      } finally {
        setBusy(false);
        // Disabled, the input lost focus to the page; take it back for the
        // next question unless the visitor has moved on to something else.
        var active = document.activeElement;
        if (!active || active === document.body) input.focus();
      }
    });
  }

  function init() {
    var widgets = document.querySelectorAll('.chat-widget');
    widgets.forEach(initWidget);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
