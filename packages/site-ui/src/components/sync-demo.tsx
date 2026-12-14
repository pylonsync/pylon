"use client";

import { useEffect, useState } from "react";

// A loop that shows one write moving through Pylon. A web app in a browser and
// a Swift app on an iPhone read the same Order table. One of them adds an
// order, the server saves it and checks the access rule, and the other app
// gets the new row. The two apps take turns. With reduced motion the panel
// shows one finished write and does not loop.

type Side = "web" | "ios";
type Row = { id: number; customer: string; total: string; fresh?: "sending" | "new" };

const WRITES: { customer: string; total: string }[] = [
	{ customer: "Ada", total: "42.00" },
	{ customer: "Lin", total: "18.50" },
	{ customer: "Sam", total: "96.10" },
	{ customer: "Kai", total: "7.25" },
	{ customer: "Noa", total: "64.80" },
	{ customer: "Eli", total: "23.40" },
];

const START: Row[] = [
	{ id: 1041, customer: "Mia", total: "31.00" },
	{ id: 1040, customer: "Raj", total: "12.75" },
	{ id: 1039, customer: "Zoe", total: "54.20" },
];

const KEEP = 4;
const NAME: Record<Side, string> = { web: "web app", ios: "iPhone app" };

/** 0: idle. 1: one app adds the row. 2: the server saves it. 3: the other app gets it. */
type Phase = 0 | 1 | 2 | 3;

function withRow(id: number, customer: string, total: string, fresh: Row["fresh"]) {
	return (rows: Row[]) =>
		[{ id, customer, total, fresh }, ...rows.map(({ fresh: _, ...r }) => r)].slice(0, KEEP);
}

function settled(rows: Row[]) {
	return rows.map(({ fresh: _, ...r }) => r);
}

export function SyncDemo() {
	const [web, setWeb] = useState<Row[]>(START);
	const [ios, setIos] = useState<Row[]>(START);
	const [from, setFrom] = useState<Side>("web");
	const [phase, setPhase] = useState<Phase>(0);
	const [orderId, setOrderId] = useState(1042);

	useEffect(() => {
		const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
		const timers: ReturnType<typeof setTimeout>[] = [];
		const later = (ms: number, fn: () => void) => timers.push(setTimeout(fn, ms));
		let n = 0;

		function write() {
			const side: Side = n % 2 === 0 ? "web" : "ios";
			const { customer, total } = WRITES[n % WRITES.length];
			const id = 1042 + n;
			n++;
			const setWriter = side === "web" ? setWeb : setIos;
			const setReader = side === "web" ? setIos : setWeb;

			setFrom(side);
			setOrderId(id);
			setPhase(1);
			setWriter(withRow(id, customer, total, "sending"));
			later(reduced ? 0 : 1100, () => setPhase(2));
			later(reduced ? 0 : 2200, () => {
				setPhase(3);
				setWriter(settled);
				setReader(withRow(id, customer, total, "new"));
			});
			if (!reduced) later(3800, () => setReader(settled));
		}

		if (reduced) {
			write();
			return () => timers.forEach(clearTimeout);
		}
		later(600, write);
		const loop = setInterval(write, 4600);
		return () => {
			clearInterval(loop);
			timers.forEach(clearTimeout);
		};
	}, []);

	const to: Side = from === "web" ? "ios" : "web";
	const steps: [Phase, string, string][] = [
		[1, `The ${NAME[from]}`, `adds order #${orderId} and shows it at once.`],
		[2, "The Pylon server", "saves the row and checks the access rule."],
		[3, "The Pylon server", `sends the new row to the ${NAME[to]}.`],
	];

	return (
		<figure className="sync-demo">
			<figcaption className="sync-caption">
				Add an order in one app. It appears in the other app.
			</figcaption>
			<div className="sync-stage">
				<div className="mock-window">
					<div className="mock-window-bar" aria-hidden="true">
						<span className="mock-lights">
							<i />
							<i />
							<i />
						</span>
						<span className="mock-tab">Orders · My App</span>
					</div>
					<div className="mock-address" aria-hidden="true">
						<svg viewBox="0 0 16 16" width="9" height="9" fill="currentColor">
							<path d="M4 7V5a4 4 0 1 1 8 0v2h1v8H3V7h1zm2 0h4V5a2 2 0 1 0-4 0v2z" />
						</svg>
						my-app.com/orders
					</div>
					<div className="mock-web">
						<div className="mock-web-head">
							<span>Orders</span>
							<span className="mock-btn" data-pressed={phase === 1 && from === "web"}>
								New order
							</span>
						</div>
						<table>
							<thead>
								<tr>
									<th>Order</th>
									<th>Customer</th>
									<th className="num">Total</th>
								</tr>
							</thead>
							<tbody>
								{web.map((r) => (
									<tr key={r.id} data-fresh={r.fresh}>
										<td className="muted">#{r.id}</td>
										<td>{r.customer}</td>
										<td className="num">${r.total}</td>
									</tr>
								))}
							</tbody>
						</table>
					</div>
				</div>

				<div className="mock-phone">
					<span className="mock-phone-btn a" aria-hidden="true" />
					<span className="mock-phone-btn b" aria-hidden="true" />
					<span className="mock-phone-btn c" aria-hidden="true" />
					<div className="mock-screen">
						<div className="mock-status" aria-hidden="true">
							<span>9:41</span>
							<span className="mock-island" />
							<span className="mock-status-icons">
								<svg viewBox="0 0 18 12" width="13" height="9" fill="currentColor">
									<rect x="0" y="8" width="3" height="4" rx="1" />
									<rect x="5" y="5" width="3" height="7" rx="1" />
									<rect x="10" y="2.5" width="3" height="9.5" rx="1" />
									<rect x="15" y="0" width="3" height="12" rx="1" />
								</svg>
								<svg viewBox="0 0 16 12" width="11" height="9" fill="currentColor">
									<path d="M8 2.2c2.3 0 4.4.9 6 2.4l1.2-1.3A10.3 10.3 0 0 0 8 .4 10.3 10.3 0 0 0 .8 3.3L2 4.6a8.5 8.5 0 0 1 6-2.4zm0 3.6c1.3 0 2.5.5 3.4 1.3l1.2-1.3A6.8 6.8 0 0 0 8 4a6.8 6.8 0 0 0-4.6 1.8l1.2 1.3c.9-.8 2.1-1.3 3.4-1.3zM8 9.4 6 11.6h4z" />
								</svg>
								<svg viewBox="0 0 26 12" width="19" height="9" fill="none">
									<rect x=".5" y=".5" width="22" height="11" rx="3" stroke="currentColor" opacity=".5" />
									<rect x="2" y="2" width="17" height="8" rx="1.8" fill="currentColor" />
									<rect x="24" y="4" width="1.5" height="4" rx=".7" fill="currentColor" opacity=".5" />
								</svg>
							</span>
						</div>
						<div className="mock-nav">
							<span className="mock-plus" data-pressed={phase === 1 && from === "ios"}>
								+
							</span>
						</div>
						<div className="mock-large-title">Orders</div>
						<ul className="mock-list">
							{ios.map((r) => (
								<li key={r.id} data-fresh={r.fresh}>
									<span>
										{r.customer}
										<small>#{r.id}</small>
									</span>
									<span className="num">${r.total}</span>
								</li>
							))}
						</ul>
						<span className="mock-home" aria-hidden="true" />
					</div>
				</div>
			</div>

			<ol className="sync-steps">
				{steps.map(([p, who, what]) => (
					<li key={p} data-state={phase === p ? "now" : phase > p ? "done" : "next"}>
						<span className="sync-step-n">{p}</span>
						<span>
							<b>{who}</b> {what}
						</span>
					</li>
				))}
			</ol>
		</figure>
	);
}
