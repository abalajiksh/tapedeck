<script lang="ts">
	import { errorNotice } from '#lib/errors.js';

	let showDetail = $state(false);
	$effect.pre(() => {
		if (!$errorNotice) showDetail = false;
	});

	function close() {
		errorNotice.set(null);
	}

	function onKey(e: KeyboardEvent) {
		if ($errorNotice && e.key === 'Escape') close();
	}

	// The response is somebody else's page, so it is shown as text, never
	// rendered, and trimmed: the point is the status and the first lines.
	let detail = $derived($errorNotice?.detail ? $errorNotice.detail.slice(0, 6000) : '');
</script>

<svelte:window onkeydown={onKey} />

{#if $errorNotice}
	<div class="dialog-backdrop" onclick={close} onkeydown={() => {}} role="presentation">
		<div
			class="dialog"
			role="alertdialog"
			aria-modal="true"
			aria-labelledby="td-error-title"
			aria-describedby="td-error-body"
			tabindex="-1"
			onclick={(e) => e.stopPropagation()}
			onkeydown={(e) => { e.stopPropagation(); onKey(e); }}
		>
			<div class="head">
				<span class="mark" aria-hidden="true">
					<svg viewBox="0 0 24 24" width="18" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 2.5 20h19L12 3z"/><path d="M12 10v4.5"/><path d="M12 17.5h.01"/></svg>
				</span>
				<div class="dialog-title" id="td-error-title">{$errorNotice.title}</div>
			</div>
			<div class="dialog-body" id="td-error-body">
				<p class="msg">{$errorNotice.message}</p>
				{#if detail}
					<button class="fold" onclick={() => (showDetail = !showDetail)} aria-expanded={showDetail}>
						{showDetail ? 'Hide details' : 'Details'}{#if $errorNotice.status} · HTTP {$errorNotice.status}{/if}
					</button>
					{#if showDetail}
						<pre class="raw">{detail}</pre>
					{/if}
				{/if}
			</div>
			<div class="dialog-actions">
				<!-- svelte-ignore a11y_autofocus -->
				<button class="btn btn-primary" onclick={close} autofocus>OK</button>
			</div>
		</div>
	</div>
{/if}

<style>
	.head { display: flex; align-items: center; gap: 10px; }
	.mark {
		display: inline-flex; align-items: center; justify-content: center;
		width: 32px; height: 32px; border-radius: 50%; flex: none;
		background: var(--td-bad-bg); color: var(--td-bad-fg);
	}
	.msg { margin: 0; line-height: 1.5; text-wrap: pretty; overflow-wrap: anywhere; }
	.fold {
		margin-top: 12px; border: none; background: none; padding: 0; cursor: pointer;
		font: inherit; font-size: 12px; color: var(--td-muted-2);
		text-decoration: underline; text-underline-offset: 3px;
	}
	.fold:hover { color: var(--td-accent); }
	.raw {
		margin: 8px 0 0; max-height: 220px; overflow: auto;
		padding: 10px 12px; border-radius: 10px;
		background: var(--td-sidebar); color: var(--td-muted);
		font-size: 11px; line-height: 1.45;
		white-space: pre-wrap; word-break: break-all;
	}
</style>
