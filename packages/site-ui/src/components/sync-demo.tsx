"use client";

import { useEffect, useState } from "react";
import {
	ChevronRight,
	Lock,
	Package,
	PanelLeft,
	Plus,
	Search,
	Settings,
	ShoppingBag,
	Users,
} from "lucide-react";

// A loop that shows one write moving through Pylon. A web app in Safari and a
// Swift app on an iPhone read the same Order table. One of them adds an order,
// the server saves it and checks the access rule, and the other app gets the
// new row. The two apps take turns. With reduced motion the panel shows one
// finished write and does not loop.
//
// Both devices are drawn at their real sizes (the iPhone at 393×852 points)
// and scaled down with CSS zoom, so the proportions and type sizes match a
// real screen.

type Side = "web" | "ios";
type Row = { id: number; customer: string; total: string; fresh?: "sending" | "new" };

const WRITES: { customer: string; total: string }[] = [
	{ customer: "Ada Park", total: "42.00" },
	{ customer: "Lin Chen", total: "18.50" },
	{ customer: "Sam Ortiz", total: "96.10" },
	{ customer: "Kai Novak", total: "7.25" },
	{ customer: "Noa Levi", total: "64.80" },
	{ customer: "Eli Brooks", total: "23.40" },
];

const START: Row[] = [
	{ id: 1041, customer: "Mia Torres", total: "31.00" },
	{ id: 1040, customer: "Raj Patel", total: "12.75" },
	{ id: 1039, customer: "Zoe Kim", total: "54.20" },
	{ id: 1038, customer: "Leo Grant", total: "88.00" },
];

const KEEP = 5;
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
		<figure className="sync-demo" aria-label="A web app and an iPhone app stay in sync">
			<div className="sync-stage">
				<div className="dev-mac" aria-label="A web app in Safari">
					<div className="mac-toolbar">
						<span className="mac-lights" aria-hidden="true">
							<i />
							<i />
							<i />
						</span>
						<PanelLeft size={16} strokeWidth={1.6} className="mac-tool" aria-hidden="true" />
						<span className="mac-url">
							<Lock size={11} strokeWidth={2.2} aria-hidden="true" />
							my-app.com/orders
						</span>
					</div>
					<div className="mac-app">
						<nav className="mac-side" aria-hidden="true">
							<div className="mac-brand">
								<span className="mac-logo" />
								Acme
							</div>
							<span className="on">
								<ShoppingBag size={15} strokeWidth={1.7} />
								Orders
							</span>
							<span>
								<Users size={15} strokeWidth={1.7} />
								Customers
							</span>
							<span>
								<Package size={15} strokeWidth={1.7} />
								Products
							</span>
							<span>
								<Settings size={15} strokeWidth={1.7} />
								Settings
							</span>
						</nav>
						<div className="mac-main">
							<div className="mac-head">
								<div>
									<h4>Orders</h4>
									<p>Today</p>
								</div>
								<span className="mac-btn" data-pressed={phase === 1 && from === "web"}>
									<Plus size={14} strokeWidth={2.2} aria-hidden="true" />
									New order
								</span>
							</div>
							<table>
								<thead>
									<tr>
										<th>Order</th>
										<th>Customer</th>
										<th>Status</th>
										<th className="num">Total</th>
									</tr>
								</thead>
								<tbody>
									{web.map((r) => (
										<tr key={r.id} data-fresh={r.fresh}>
											<td className="muted">#{r.id}</td>
											<td>{r.customer}</td>
											<td className="muted">{r.fresh === "sending" ? "Saving…" : "Paid"}</td>
											<td className="num">${r.total}</td>
										</tr>
									))}
								</tbody>
							</table>
						</div>
					</div>
				</div>

				<div className="dev-phone" aria-label="A Swift app on an iPhone">
					<span className="ph-btn ph-action" aria-hidden="true" />
					<span className="ph-btn ph-up" aria-hidden="true" />
					<span className="ph-btn ph-down" aria-hidden="true" />
					<span className="ph-btn ph-power" aria-hidden="true" />
					<div className="ph-screen">
						<div className="ph-status" aria-hidden="true">
							<span className="ph-time">9:41</span>
							<span className="ph-island" />
							<span className="ph-icons">
								<svg viewBox="0 0 18 12" width="18" height="12" fill="currentColor">
									<rect x="0" y="8" width="3" height="4" rx="1" />
									<rect x="5" y="5.5" width="3" height="6.5" rx="1" />
									<rect x="10" y="3" width="3" height="9" rx="1" />
									<rect x="15" y="0" width="3" height="12" rx="1" />
								</svg>
								<svg viewBox="0 0 16 12" width="16" height="12" fill="currentColor">
									<path d="M8 2.3c2.3 0 4.4.9 6 2.4l1.3-1.3A10.4 10.4 0 0 0 8 .4 10.4 10.4 0 0 0 .7 3.4L2 4.7a8.6 8.6 0 0 1 6-2.4zm0 3.6c1.3 0 2.5.5 3.4 1.3l1.3-1.3A6.6 6.6 0 0 0 8 4.1a6.6 6.6 0 0 0-4.7 1.8l1.3 1.3C5.5 6.4 6.7 5.9 8 5.9zm0 3.4L6 11.4h4z" />
								</svg>
								<svg viewBox="0 0 27 13" width="27" height="13" fill="none">
									<rect x=".5" y=".5" width="23" height="12" rx="3.8" stroke="currentColor" opacity=".4" />
									<rect x="2" y="2" width="20" height="9" rx="2.5" fill="currentColor" />
									<path d="M25 4.5v4a2.2 2.2 0 0 0 0-4z" fill="currentColor" opacity=".4" />
								</svg>
							</span>
						</div>
						<div className="ph-nav">
							<span className="ph-plus" data-pressed={phase === 1 && from === "ios"}>
								<Plus size={22} strokeWidth={2.4} aria-hidden="true" />
							</span>
						</div>
						<h4 className="ph-title">Orders</h4>
						<div className="ph-search" aria-hidden="true">
							<Search size={16} strokeWidth={2.2} />
							Search
						</div>
						<ul className="ph-list">
							{ios.map((r) => (
								<li key={r.id} data-fresh={r.fresh}>
									<span className="ph-cell">
										<span>{r.customer}</span>
										<small>#{r.id}</small>
									</span>
									<span className="ph-total">${r.total}</span>
									<ChevronRight size={16} strokeWidth={2.4} className="ph-chev" aria-hidden="true" />
								</li>
							))}
						</ul>
						<div className="ph-tabs" aria-hidden="true">
							<span className="on">
								<ShoppingBag size={24} strokeWidth={1.8} />
								Orders
							</span>
							<span>
								<Users size={24} strokeWidth={1.8} />
								Customers
							</span>
							<span>
								<Settings size={24} strokeWidth={1.8} />
								Settings
							</span>
						</div>
						<span className="ph-home" aria-hidden="true" />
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
