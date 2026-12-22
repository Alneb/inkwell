<script>
  // A small count with − and +; what is typed is brought into range when leaving the field.
  let { id, value = $bindable(1), min = 1, max = 99, label = "" } = $props();
  const fix = (v) => Math.min(max, Math.max(min, Math.round(Number(v)) || min));
</script>

<div class="stepper">
  <button type="button" aria-label={`${label} −1`} disabled={value <= min} onclick={() => (value = fix(fix(value) - 1))}>−</button>
  <input {id} type="number" inputmode="numeric" {min} {max} bind:value onchange={() => (value = fix(value))} />
  <button type="button" aria-label={`${label} +1`} disabled={value >= max} onclick={() => (value = fix(fix(value) + 1))}>+</button>
</div>

<style>
  .stepper { display: flex; border: 1px solid var(--ins-ink); background: var(--ins-panel); }
  button { all: unset; cursor: pointer; width: 36px; text-align: center; padding: 6px 0; }
  button:hover:not([disabled]) { background: var(--ins-sunken); }
  button:focus-visible { outline: 2px solid var(--ins-accent); outline-offset: -2px; }
  button[disabled] { opacity: .35; cursor: default; }
  input { width: 40px; border: 0; border-left: 1px solid var(--ins-ink); border-right: 1px solid var(--ins-ink); background: transparent; text-align: center; font-family: var(--ins-mono); font-size: 13px; appearance: textfield; -moz-appearance: textfield; }
  input::-webkit-inner-spin-button { -webkit-appearance: none; }
  @media (pointer: coarse) { button { width: 44px; padding: 10px 0; } input { font-size: 16px; } }
</style>
