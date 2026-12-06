import { useEffect, useState } from 'react';

export function App({ url, serverTime, rendering, visits, items }) {
	const [count, setCount] = useState(42);
	const [hydrated, setHydrated] = useState(false);

	useEffect(() => setHydrated(true), []);

	return (
		<main className="card">
			<h1>React on a Rust server</h1>
			<p className="muted">
				Page <code>{url}</code>, server data from {serverTime}.
			</p>

			<dl className="info">
				<dt>HTML rendered</dt>
				<dd>
					{rendering === 'ssr'
						? 'on the server (SSR)'
						: 'in the browser (CSR)'}
				</dd>
				<dt>React in the browser</dt>
				<dd>{hydrated ? 'running' : 'not loaded yet'}</dd>
				<dt>Your visits (memory session)</dt>
				<dd>{visits}</dd>
			</dl>

			<ul className="features">
				{items.map((item) => (
					<li key={item}>{item}</li>
				))}
			</ul>

			<div className="actions">
				<button
					className="btn"
					type="button"
					onClick={() => setCount((c) => c + 1)}
				>
					Clicks: {count}
				</button>
			</div>
		</main>
	);
}
