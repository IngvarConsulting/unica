// Скрипт страницы: тема, выбор агента и живое число звёзд.
//
// Он попадает в <head> телом, до разметки: тему надо решить раньше первой
// отрисовки, иначе тёмная страница мигнёт светлой.
(function () {
  "use strict";

  var KEY = "unica-theme";
  var root = document.documentElement;
  var dark = window.matchMedia ? window.matchMedia("(prefers-color-scheme: dark)") : null;

  // Хранилище может быть недоступно: приватное окно, запрет на данные сайта.
  // Тема — украшение, поэтому отказ хранилища не должен ронять страницу.
  function stored() {
    try {
      var value = window.localStorage.getItem(KEY);
      return value === "light" || value === "dark" ? value : null;
    } catch (error) {
      return null;
    }
  }

  function remember(value) {
    try {
      window.localStorage.setItem(KEY, value);
    } catch (error) {
      /* не сохранилось — тема доживёт до конца страницы */
    }
  }

  function system() {
    return dark && dark.matches ? "dark" : "light";
  }

  function current() {
    return stored() || system();
  }

  function apply(theme) {
    root.setAttribute("data-theme", theme);
    var meta = document.querySelector('meta[name="theme-color"]');
    if (meta) {
      meta.setAttribute("content", theme === "dark" ? "#0D1117" : "#F8FAFC");
    }
    var button = document.querySelector(".theme");
    if (button) {
      // Значок показывает, куда переключит, а не где мы сейчас.
      var next = theme === "dark" ? "light" : "dark";
      button.setAttribute("data-shows", next);
      button.setAttribute("aria-label", next === "dark" ? "Тёмная тема" : "Светлая тема");
    }
  }

  apply(current());

  // Пока человек не выбрал сам, страница идёт за системой — в том числе
  // когда та переключается на закате, при уже открытой странице.
  if (dark && dark.addEventListener) {
    dark.addEventListener("change", function () {
      if (!stored()) {
        apply(system());
      }
    });
  }

  function ready(run) {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", run);
    } else {
      run();
    }
  }

  ready(function () {
    apply(current());

    // Выбор общий для главной и канала next. Явная ссылка имеет приоритет;
    // без хранилища переключение продолжает работать на радиокнопках и CSS.
    var hosts = document.querySelectorAll('input[name="host"][data-host]');
    function selectHost(value) {
      return Array.prototype.some.call(hosts, function (radio) {
        if (radio.getAttribute("data-host") !== value) return false;
        radio.checked = true;
        return true;
      });
    }
    function selectLinkedHost() {
      return selectHost(window.location.hash.slice(1));
    }
    if (!selectLinkedHost()) {
      try {
        selectHost(window.localStorage.getItem("unica-host"));
      } catch (error) { /* хранилище недоступно */ }
    }
    window.addEventListener("hashchange", selectLinkedHost);
    Array.prototype.forEach.call(hosts, function (radio) {
      var host = radio.getAttribute("data-host");
      radio.addEventListener("change", function () {
        if (!radio.checked) return;
        try {
          window.localStorage.setItem("unica-host", host);
        } catch (error) { /* выбор доживёт до конца страницы */ }
      });
    });

    // Навигация на телефоне прокручивается вбок. Тающий край показываем
    // только когда пункты действительно не поместились: класс ставится по
    // замеру и снимается при повороте экрана.
    var nav = document.querySelector("header nav");
    if (nav) {
      var hint = function () {
        nav.classList.toggle("is-scrollable", nav.scrollWidth > nav.clientWidth + 1);
      };
      hint();
      window.addEventListener("resize", hint);
    }

    var button = document.querySelector(".theme");
    if (button) {
      button.addEventListener("click", function () {
        var next = current() === "dark" ? "light" : "dark";
        remember(next);
        apply(next);
      });
    }

    // Блок, который прокручивается вбок, на телефоне об этом не сообщает:
    // полосы нет, а обрезанный край читается как конец содержимого. Поэтому,
    // впервые появившись на экране, он один раз качается и возвращается —
    // подсказка без единого слова. Тем, кто просил меньше движения, её не
    // показываем.
    var still = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");
    var scrollable = document.querySelectorAll(".table-wrap, .addr, .diagram-wrap");
    if (scrollable.length && window.IntersectionObserver && !(still && still.matches)) {
      // Кадры считаем сами: `scrollTo({behavior:"smooth"})` молча ничего не
      // делает там, где сглаживание отключено, и подсказка бы не показалась.
      var glide = function (node, from, to, span, done) {
        var start = 0;
        var step = function (now) {
          start = start || now;
          var part = Math.min(1, (now - start) / span);
          var eased = part < 0.5 ? 2 * part * part : 1 - Math.pow(-2 * part + 2, 2) / 2;
          node.scrollLeft = from + (to - from) * eased;
          if (part < 1) {
            window.requestAnimationFrame(step);
          } else if (done) {
            done();
          }
        };
        window.requestAnimationFrame(step);
      };

      var nudge = function (node) {
        var far = Math.min(30, node.scrollWidth - node.clientWidth);
        if (far < 10 || node.scrollLeft > 0) {
          return;
        }
        glide(node, 0, far, 280, function () {
          window.setTimeout(function () {
            glide(node, far, 0, 340);
          }, 140);
        });
      };
      var watcher = new IntersectionObserver(
        function (entries) {
          entries.forEach(function (entry) {
            if (entry.isIntersecting) {
              watcher.unobserve(entry.target);
              nudge(entry.target);
            }
          });
        },
        { threshold: 0.35 }
      );
      Array.prototype.forEach.call(scrollable, function (node) {
        watcher.observe(node);
      });
    }

    var icons =
      '<svg class="i-copy" viewBox="0 0 24 24" aria-hidden="true"><rect x="9" y="9" width="12" height="12" rx="2.5"/><path d="M15 5.5V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h.5"/></svg>' +
      '<svg class="i-done" viewBox="0 0 24 24" aria-hidden="true"><path d="M4.5 12.5 9.5 17.5 19.5 6.5"/></svg>';
    Array.prototype.forEach.call(document.querySelectorAll('#install .cmd'), function (box) {
      var code = box.querySelector('code');
      var button = document.createElement('button');
      button.className = 'copy';
      button.type = 'button';
      button.title = 'Скопировать';
      button.setAttribute('aria-label', 'Скопировать команду ' + code.textContent);
      button.innerHTML = icons;
      button.addEventListener('click', function () {
        var text = code.textContent;
        var done = function () {
          button.classList.add('copied');
          setTimeout(function () { button.classList.remove('copied'); }, 1600);
        };
        var select = function () {
          var area = document.createElement('textarea');
          area.value = text;
          document.body.append(area);
          area.select();
          document.execCommand('copy');
          area.remove();
          done();
        };
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).then(done, select);
        } else {
          select();
        }
      });
      box.appendChild(button);
    });

    // Звёзды печатаются при сборке, поэтому число видно и без сети, и без
    // скрипта. Здесь оно только освежается: у публичного API нет ключа и
    // есть CORS, а отказ — просто оставленное прежним число.
    var stars = document.querySelector("[data-stars]");
    if (stars && window.fetch) {
      fetch("https://api.github.com/repos/IngvarConsulting/unica")
        .then(function (response) {
          return response.ok ? response.json() : null;
        })
        .then(function (repository) {
          if (repository && typeof repository.stargazers_count === "number") {
            stars.textContent = String(repository.stargazers_count);
          }
        })
        .catch(function () {
          /* сеть промолчала — остаётся число сборки */
        });
    }
  });
})();
