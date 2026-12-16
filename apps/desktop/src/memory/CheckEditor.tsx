import { useId } from "react";

export function CheckEditor({
  value,
  onChange,
}: {
  value: string;
  onChange: (value: string) => void;
}) {
  const id = useId();
  return (
    <div className="proposed-check">
      <label htmlFor={id}>Check command</label>
      <textarea
        id={id}
        spellCheck={false}
        rows={3}
        placeholder={"cargo\ntest"}
        value={value}
        onChange={(e) => onChange(e.currentTarget.value)}
        aria-describedby={id + "-hint"}
      />
      <small id={id + "-hint"}>
        Enter the program and each argument on separate lines. Saving proposes
        this check on matching tasks. You approve each run in the plan.
      </small>
    </div>
  );
}
