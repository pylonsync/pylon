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
			<div className="sync-clients">
				<div className="sync-browser">
					<div className="sync-browser-bar" aria-hidden="true">
						<span className="sync-dots">
							<i />
							<i />
							<i />
						</span>
						<span className="sync-url">my-app.com/orders</span>
					</div>
					<div className="sync-app-head">
						<span>Orders</span>
						<span className="sync-add" data-pressed={phase === 1 && from === "web"}>
							+ add order
						</span>
					</div>
					<table>
						<thead>
							<tr>
								<th>order</th>
								<th>customer</th>
								<th className="num">total</th>
							</tr>
						</thead>
						<tbody>
							{web.map((r) => (
								<tr key={r.id} data-fresh={r.fresh}>
									<td className="dim">#{r.id}</td>
									<td>{r.customer}</td>
									<td className="num">${r.total}</td>
								</tr>
							))}
						</tbody>
					</table>
					<div className="sync-device">React in a web browser</div>
				</div>

				<div className="sync-phone">
					<div className="sync-phone-status" aria-hidden="true">
						<span>9:41</span>
						<span className="sync-notch" />
						<span />
					</div>
					<div className="sync-app-head">
						<span>Orders</span>
						<span className="sync-add" data-pressed={phase === 1 && from === "ios"}>
							+
						</span>
					</div>
					<ul>
						{ios.map((r) => (
							<li key={r.id} data-fresh={r.fresh}>
								<span>{r.customer}</span>
								<span className="num">${r.total}</span>
							</li>
						))}
					</ul>
					<div className="sync-device">Swift on an iPhone</div>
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
