/*
 * The homepage presence card. Plays a short loop of what a friend sees on
 * your Discord profile: hideout, queue, then a match with the clock running.
 *
 * Text follows the default config and the presence rules ported in
 * assets/demo.js (see the source references there). Hero names and art come
 * from the same hero API the app uses. If that fetch fails, or the visitor
 * prefers reduced motion, the static markup in index.html stays as it is.
 */
(function () {
  'use strict';

  var HEROES_URL = 'https://api.deadlock-api.com/v1/assets/heroes';
  var MATCH_PUSH_SECS = 5;   // the app refreshes the match clock every 5s
  var SWAP_MS = 200;         // matches --dur in css/style.css

  var card = document.getElementById('home-card');
  if (!card) return;

  var el = {
    large: document.getElementById('home-large'),
    small: document.getElementById('home-small'),
    details: document.getElementById('home-details'),
    state: document.getElementById('home-state'),
    time: document.getElementById('home-time')
  };

  var reduceMotion = window.matchMedia &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  var pad = function (n) { return n < 10 ? '0' + n : String(n); };

  function clock(sec) {
    var m = Math.floor(sec / 60);
    return pad(m) + ':' + pad(sec % 60);
  }

  function elapsed(sec) {
    return Math.floor(sec / 60) + ':' + pad(sec % 60) + ' elapsed';
  }

  // One loop per hero: [phase, how long it stays on screen in ms].
  var SCRIPT = [['Hideout', 4000], ['InQueue', 4000], ['InMatch', 14000]];

  function lines(hero, phase, matchSecs) {
    switch (phase) {
      case 'Hideout':
        return { details: hero.hideout || 'In the Hideout', state: '' };
      case 'InQueue':
        return { details: 'Playing as ' + hero.name, state: 'Searching for a Match...' };
      default:
        return {
          details: 'Playing as ' + hero.name,
          state: 'In Match: Standard Match - ' + clock(matchSecs)
        };
    }
  }

  function start(heroes) {
    var heroIdx = Math.floor(Math.random() * heroes.length);
    var step = 0;
    var appStart = Date.now();
    var matchSecs = 0;
    var matchTimer = null;

    function paint(hero, phase) {
      var l = lines(hero, phase, matchSecs);
      el.details.textContent = l.details;
      el.state.textContent = l.state;
      el.state.hidden = !l.state;
    }

    function show() {
      var hero = heroes[heroIdx];
      var phase = SCRIPT[step][0];

      card.classList.add('is-swapping');
      setTimeout(function () {
        if (el.large.getAttribute('src') !== hero.art) {
          el.large.src = hero.art;
          el.large.alt = hero.name;
        }
        el.small.hidden = false;
        matchSecs = 240 + MATCH_PUSH_SECS * Math.floor(Math.random() * 120);
        paint(hero, phase);
        card.classList.remove('is-swapping');
      }, SWAP_MS);

      clearInterval(matchTimer);
      if (phase === 'InMatch') {
        matchTimer = setInterval(function () {
          matchSecs += MATCH_PUSH_SECS;
          paint(hero, phase);
        }, MATCH_PUSH_SECS * 1000);
      }

      setTimeout(function () {
        step = (step + 1) % SCRIPT.length;
        if (step === 0) heroIdx = (heroIdx + 1) % heroes.length;
        show();
      }, SCRIPT[step][1]);
    }

    setInterval(function () {
      el.time.textContent = elapsed(Math.floor((Date.now() - appStart) / 1000));
    }, 1000);

    show();
  }

  if (reduceMotion || !window.fetch) return;

  fetch(HEROES_URL)
    .then(function (r) { if (!r.ok) throw new Error('HTTP ' + r.status); return r.json(); })
    .then(function (list) {
      var heroes = list
        .filter(function (h) {
          return h.player_selectable && !h.disabled && h.name && h.images && h.images.icon_hero_card;
        })
        .map(function (h) {
          return { name: h.name, hideout: h.hideout_rich_presence || '', art: h.images.icon_hero_card };
        });
      if (heroes.length) start(heroes);
    })
    .catch(function () { /* keep the static card */ });
}());
