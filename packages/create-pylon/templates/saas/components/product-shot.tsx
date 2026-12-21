/** A region of a 1440x900 screenshot, as fractions of its width and height. */
export type ShotCrop = {
  left: number;
  top: number;
  width: number;
  /** Width / height of the visible region. */
  ratio: number;
};

/**
 * A product screenshot in a two-layer frame: a tinted outer tray and the
 * image inside it with its own hairline. `crop` shows one region of the
 * full-screen capture, scaled to fill the frame.
 */
export function ProductShot({
  src,
  alt,
  crop,
  priority = false,
  className = "",
}: {
  src: string;
  alt: string;
  crop?: ShotCrop;
  priority?: boolean;
  className?: string;
}) {
  // Screenshots are 1440x900 CSS pixels (captured at 2x).
  const IMAGE_RATIO = 1440 / 900;
  return (
    <div
      className={`rounded-[18px] bg-foreground/[0.035] p-1.5 ring-1 ring-foreground/[0.06] sm:rounded-[22px] sm:p-2 ${className}`}
    >
      <div
        className="overflow-hidden rounded-[13px] bg-background shadow-[0_0_0_1px_rgba(0,0,0,0.06),0_24px_48px_-24px_rgba(24,24,60,0.25)] sm:rounded-[15px]"
        style={{ aspectRatio: crop ? crop.ratio : IMAGE_RATIO }}
      >
        <img
          src={src}
          alt={alt}
          loading={priority ? "eager" : "lazy"}
          decoding="async"
          width={1440}
          height={900}
          className="block h-auto max-w-none"
          style={
            crop
              ? {
                  width: `${100 / crop.width}%`,
                  // Percentage margins resolve against the frame's WIDTH, so
                  // the top offset is converted from image-height units.
                  marginLeft: `-${(crop.left / crop.width) * 100}%`,
                  marginTop: `-${(crop.top / crop.width / IMAGE_RATIO) * 100}%`,
                }
              : { width: "100%" }
          }
        />
      </div>
    </div>
  );
}
