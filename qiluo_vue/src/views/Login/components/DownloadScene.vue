<script setup lang="ts">
// Media tiles connect to the two sides of the receiver in the same SVG coordinates.
const media = [
  { x: 140, y: 146, icon: 'M-9-11 11 0-9 11Z', route: 'M140 176v47l87 87' },
  {
    x: 500,
    y: 146,
    icon: 'M-13-10h26v20h-26z M-13 6l8-8 6 6 4-4 8 8 M5-5h1',
    route: 'M500 176v47l-87 87'
  },
  {
    x: 65,
    y: 252,
    icon: 'M-4 6v-15l14-3v15m-14 3a4 3 0 1 0 0 .1M10 3a4 3 0 1 0 0 .1',
    route: 'M65 282v10l46 46h80'
  },
  {
    x: 575,
    y: 252,
    icon: 'M-9-12h12l6 6v18h-18z M2-12v7h7 M-4 0h8 M-4 5h6',
    route: 'M575 282v10l-46 46h-80'
  }
]
</script>

<template>
  <svg
    class="download-scene"
    viewBox="0 0 640 432"
    fill="none"
    aria-hidden="true"
    focusable="false"
  >
    <defs>
      <radialGradient id="transfer-glow">
        <stop stop-color="#12dfff" />
        <stop offset=".5" stop-color="#068aff" stop-opacity=".64" />
        <stop offset="1" stop-color="#0066ff" stop-opacity="0" />
      </radialGradient>
      <linearGradient id="transfer-tile" x2=".35" y2="1">
        <stop stop-color="#1257ae" />
        <stop offset="1" stop-color="#041743" />
      </linearGradient>
      <linearGradient id="transfer-light" x2=".3" y2="1">
        <stop stop-color="#a3fdff" />
        <stop offset=".45" stop-color="#2ec6ff" />
        <stop offset="1" stop-color="#165cfb" />
      </linearGradient>
      <linearGradient id="transfer-arrow" x2="0" y2="1">
        <stop stop-color="#2edaff" />
        <stop offset="1" stop-color="#eaffff" />
      </linearGradient>
      <g id="transfer-circuit" stroke="#2083ff" stroke-opacity=".36">
        <path
          d="M12 166h42l51 51v24l70 70h23M32 155h29l55 55v25l65 65h8M16 316h36l45 45h58M61 76h68l44 44h49M80 66h54l44 44h26M182 152h42M230 183h-29v32l28 28v32"
        />
        <path
          d="M110 125 78 93H30M3 327h44l45 45h40M28 209l-27-27M153 54l45 45h36"
          stroke-dasharray="2 5"
        />
        <path
          d="M91 236v-15l-30-30h-26M41 287v13l41 41M169 120l-28-28"
          stroke="#4ae7ff"
          stroke-opacity=".75"
        />
        <g fill="#298eff">
          <circle cx="61" cy="76" r="2.5" />
          <circle cx="32" cy="155" r="2.5" />
          <circle cx="155" cy="361" r="3" />
          <circle cx="229" cy="275" r="2.5" />
          <circle cx="201" cy="183" r="2" />
          <circle cx="35" cy="191" r="2" />
        </g>
      </g>
      <path
        id="transfer-packet"
        d="M-23-12 0 2 23-12v10L0 13-23-2Z"
        fill="url(#transfer-arrow)"
        stroke="#9ffaff"
        stroke-linejoin="round"
      />
    </defs>

    <use href="#transfer-circuit" />
    <use href="#transfer-circuit" transform="translate(640) scale(-1 1)" />
    <image href="@/assets/imgs/receiver.svg" width="640" height="432" />
    <g v-for="(item, index) in media" :key="item.icon">
      <path :d="item.route" stroke="#218afa" stroke-width="1.5" />
      <path
        :d="item.route"
        pathLength="100"
        class="signal"
        :style="{ animationDelay: -index * 0.6 + 's' }"
      />
      <g :transform="'translate(' + item.x + ' ' + item.y + ')'">
        <circle r="53" fill="url(#transfer-glow)" opacity=".48" />
        <rect x="-27" y="-25" width="54" height="54" rx="14" fill="#0d3c99" stroke="#0a82ff" />
        <rect
          x="-27"
          y="-29"
          width="54"
          height="54"
          rx="14"
          fill="url(#transfer-tile)"
          stroke="url(#transfer-light)"
          stroke-width="1.5"
        />
        <path
          :d="item.icon"
          transform="translate(0 -2)"
          :fill="index === 0 ? '#7beaff' : 'none'"
          stroke="#8af4ff"
          stroke-width="2.8"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
        <circle cy="30" r="3" stroke="#26aeff" stroke-width="2" fill="#ddffff" />
      </g>
    </g>

    <g transform="translate(320 125)">
      <circle r="124" fill="url(#transfer-glow)" opacity=".82" />
      <circle r="100" stroke="#1e88ff" stroke-opacity=".4" stroke-dasharray="2 5" />
      <circle r="92" stroke="#3ea1ff" stroke-opacity=".42" />
      <g class="orbit">
        <circle
          r="92"
          stroke="url(#transfer-light)"
          stroke-width="3"
          stroke-dasharray="32 6 5 13 74 159"
        />
        <circle cx="92" r="4" fill="#ecffff" />
        <circle cx="-92" r="4" fill="#ecffff" />
      </g>
      <circle r="83" stroke="#3bd3ff" stroke-width="4" stroke-dasharray="1 6.24" opacity=".76" />
      <circle r="72" fill="#092a6d" fill-opacity=".7" stroke="#1c80fd" stroke-width="4" />
      <g class="progress">
        <circle
          r="72"
          stroke="url(#transfer-light)"
          stroke-width="4"
          stroke-linecap="round"
          stroke-dasharray="290 163"
        />
        <circle cx="72" r="16" fill="url(#transfer-glow)" />
        <circle cx="72" r="4" fill="#fff" />
      </g>
      <circle r="62" fill="#168add" stroke="#6fecff" stroke-width="1.5" />
      <image href="/telegram.svg" x="-61" y="-61" width="122" height="122" />
    </g>

    <g transform="translate(320 338)">
      <ellipse class="ripple" rx="74" ry="19" stroke="#9bffff" stroke-width="2" />
      <ellipse class="pulse" rx="64" ry="10" fill="#e8ffff" />
      <ellipse
        class="scan"
        rx="99"
        ry="26"
        stroke="#69fdff"
        stroke-width="2.5"
        stroke-dasharray="32 22 7 8 9 30"
      />
    </g>
    <g class="streams" stroke="#8cfbff" stroke-width="2">
      <path d="M238 207v106m26-103v122m100-120v116m31-130v116" stroke-dasharray="4 22 12 44 2 44" />
      <path
        d="M255 193v134m25-107v110m105-136v135m-24-105v106"
        stroke-dasharray="10 20 3 42 2 51"
      />
    </g>
    <g transform="translate(320 221)">
      <use
        v-for="i in 4"
        :key="i"
        href="#transfer-packet"
        class="packet"
        :style="{ animationDelay: -i * 0.6 + 's' }"
      />
    </g>
  </svg>
</template>

<style scoped>
.download-scene {
  display: block;
  pointer-events: none;
}

.signal {
  stroke: #a1ffff;
  stroke-width: 3;
  stroke-linecap: round;
  stroke-dasharray: 12 88;
  animation: transmit 2.4s linear infinite;
}

.orbit {
  animation: spin 9.6s linear infinite;
}

.progress {
  animation: spin 4.8s linear infinite reverse;
}

.packet {
  animation: download 2.4s linear infinite;
}

.streams {
  animation: stream 1.2s linear infinite;
}

.scan {
  animation: scan 2.4s linear infinite;
}

.ripple {
  animation: ripple 2.4s ease-out infinite;
}

.pulse {
  animation: pulse 1.2s ease-in-out infinite alternate;
}

@keyframes transmit {
  to {
    stroke-dashoffset: -100;
  }
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}

@keyframes download {
  0% {
    opacity: 0;
    transform: translateY(0);
  }

  45%,
  65% {
    opacity: 1;
  }

  100% {
    opacity: 0;
    transform: translateY(116px);
  }
}

@keyframes stream {
  to {
    stroke-dashoffset: -128;
  }
}

@keyframes scan {
  to {
    stroke-dashoffset: 108;
  }
}

@keyframes ripple {
  0% {
    opacity: 1;
  }

  100% {
    opacity: 0;
    transform: scale(2.45);
  }
}

@keyframes pulse {
  from {
    opacity: 0.08;
  }

  to {
    opacity: 0.5;
  }
}

@media (prefers-reduced-motion: reduce) {
  .download-scene * {
    animation-play-state: paused;
  }
}
</style>
