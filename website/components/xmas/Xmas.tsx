export function Lights({ className = '' }: { className?: string }) {
  return <Bulbs className={`lights ${className}`} />
}

export function Tree({ className = '' }: { className?: string }) {
  return <Bulbs className={`tree ${className}`} />
}

function Bulbs({ className }: { className: string }) {
  return (
    <span className={className} aria-hidden="true">
      <i />
      <i />
      <i />
    </span>
  )
}
